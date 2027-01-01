use anyhow::{Context as _, Result};
use collections::HashMap;
use cpal::{Error, ErrorKind, default_host, traits::HostTrait};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext, Global, Task};

use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Source, mixer::Mixer, source::Buffered};
use std::{
    io::Cursor,
    time::{Duration, Instant},
};
use util::ResultExt;

use crate::Sound;

use super::{CHANNEL_COUNT, SAMPLE_RATE};

const IDLE_OUTPUT_TIMEOUT: Duration = Duration::from_secs(2);
const FALLBACK_SOUND_DURATION: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Audio {
    output: Option<(MixerDeviceSink, Mixer)>,
    output_error_task: Option<Task<()>>,
    output_close_deadline: Option<Instant>,
    output_close_task: Option<Task<()>>,
    source_cache: HashMap<Sound, Buffered<Decoder<Cursor<Vec<u8>>>>>,
}

impl Global for Audio {}

impl Audio {
    fn ensure_output_exists(&mut self, cx: &mut App) -> Result<&Mixer> {
        #[cfg(debug_assertions)]
        log::warn!(
            "Audio does not sound correct without optimizations. Use a release build to debug audio issues"
        );

        if self.output.is_none() {
            let (error_callback, error_task) = output_error_handler(cx);
            let output = open_output_stream(error_callback)?;
            self.output = Some(output);
            self.output_error_task = Some(error_task);
        }

        Ok(self
            .output
            .as_ref()
            .map(|(_, mixer)| mixer)
            .expect("we only get here if opening the outputstream succeeded"))
    }

    pub fn play_sound(sound: Sound, cx: &mut App) {
        cx.update_default_global(|this: &mut Self, cx| {
            let source = this.sound_source(sound, cx).log_err()?;
            let duration = source.total_duration().unwrap_or(FALLBACK_SOUND_DURATION);
            let output_mixer = this
                .ensure_output_exists(cx)
                .context("Could not get output mixer")
                .log_err()?;

            output_mixer.add(source);
            this.schedule_output_close(duration, cx);
            Some(())
        });
    }

    fn schedule_output_close(&mut self, sound_duration: Duration, cx: &mut App) {
        let delay = sound_duration + IDLE_OUTPUT_TIMEOUT;
        let deadline = cx.background_executor().now() + delay;
        if self
            .output_close_deadline
            .is_some_and(|existing| existing >= deadline)
        {
            return;
        }

        self.output_close_deadline = Some(deadline);
        self.output_close_task = Some(cx.spawn(async move |cx| {
            cx.background_executor().timer(delay).await;
            cx.update(Audio::end_call);
        }));
    }

    pub fn end_call(cx: &mut App) {
        cx.update_default_global(|audio: &mut Self, _cx| {
            audio.output_close_task.take();
            audio.output_close_deadline.take();
            audio.output_error_task.take();
            audio.output.take();
        });
    }

    fn sound_source(&mut self, sound: Sound, cx: &App) -> Result<impl Source + use<>> {
        if let Some(wav) = self.source_cache.get(&sound) {
            return Ok(wav.clone());
        }

        let path = format!("sounds/{}.wav", sound.file());
        let bytes = cx
            .asset_source()
            .load(&path)?
            .map(anyhow::Ok)
            .with_context(|| format!("No asset available for path {path}"))??
            .into_owned();
        let cursor = Cursor::new(bytes);
        let source = Decoder::new(cursor)?.buffered();

        self.source_cache.insert(sound, source.clone());

        Ok(source)
    }
}

fn default_output_device() -> anyhow::Result<cpal::Device> {
    let host = default_host();
    let device = host
        .default_output_device()
        .context("no audio output device available")?;

    // CPAL's virtual default devices use ActivateAudioInterfaceAsync, which can fail
    // with RPC_E_CHANGED_MODE. Resolve a concrete WASAPI endpoint instead; the
    // current default is selected again when the stream is reopened.
    #[cfg(target_os = "windows")]
    let device = host
        .device_by_id(&device.id()?)
        .context("default audio endpoint is no longer available")?;

    Ok(device)
}

fn open_output_stream(
    error_callback: impl FnMut(Error) + Send + 'static,
) -> anyhow::Result<(MixerDeviceSink, Mixer)> {
    let device = default_output_device()?;
    let mut output_handle = DeviceSinkBuilder::from_device(device)?
        .with_buffer_size(cpal::BufferSize::Default)
        .with_error_callback(error_callback)
        .open_stream()
        .context("Could not open output stream")?;
    output_handle.log_on_drop(false);
    log::info!("Output stream: {:?}", output_handle);

    let (output_mixer, source) = rodio::mixer::mixer(CHANNEL_COUNT, SAMPLE_RATE);
    // otherwise the mixer ends as it's empty
    output_mixer.add(rodio::source::Zero::new(CHANNEL_COUNT, SAMPLE_RATE));
    output_handle.mixer().add(source);

    Ok((output_handle, output_mixer))
}

fn output_error_handler(cx: &mut App) -> (impl FnMut(Error) + Send + 'static + use<>, Task<()>) {
    let (sender, receiver) = oneshot::channel();
    let mut sender = Some(sender);
    let callback = move |error: Error| {
        if matches!(
            error.kind(),
            ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
        ) {
            return;
        }
        if let Some(sender) = sender.take() {
            sender.send(error).ok();
        }
    };
    let task = cx.spawn(async move |cx| {
        if let Ok(error) = receiver.await {
            log::error!("Audio output stream failed: {error}");
            cx.update(Audio::end_call);
        }
    });
    (callback, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn test_output_error_handler(cx: &mut TestAppContext) {
        for error_kind in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
            ErrorKind::BackendError,
        ] {
            let mut callback = cx.update(install_output_error_handler);
            for recoverable_kind in [
                ErrorKind::Xrun,
                ErrorKind::DeviceChanged,
                ErrorKind::RealtimeDenied,
            ] {
                callback(Error::new(recoverable_kind));
                cx.run_until_parked();
                cx.update(|cx| assert!(cx.global::<Audio>().output_error_task.is_some()));
            }

            callback(Error::new(error_kind));
            callback(Error::new(error_kind));
            cx.run_until_parked();
            cx.update(|cx| assert!(cx.global::<Audio>().output_error_task.is_none()));
        }
    }

    #[gpui::test]
    fn test_output_error_handler_cancellation(cx: &mut TestAppContext) {
        for error_before_close in [false, true] {
            let mut old_callback = cx.update(install_output_error_handler);
            if error_before_close {
                old_callback(Error::new(ErrorKind::DeviceNotAvailable));
            }
            cx.update(Audio::end_call);

            let mut callback = cx.update(install_output_error_handler);
            old_callback(Error::new(ErrorKind::DeviceNotAvailable));
            cx.run_until_parked();
            cx.update(|cx| assert!(cx.global::<Audio>().output_error_task.is_some()));

            callback(Error::new(ErrorKind::StreamInvalidated));
            cx.run_until_parked();
            cx.update(|cx| assert!(cx.global::<Audio>().output_error_task.is_none()));
        }

        let callback = cx.update(install_output_error_handler);
        drop(callback);
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.global::<Audio>().output_error_task.is_some()));
        cx.update(Audio::end_call);
    }

    #[gpui::test]
    fn test_schedule_output_close(cx: &mut TestAppContext) {
        let sound_duration = Duration::from_secs(1);
        cx.update(|cx| {
            cx.update_default_global(|audio: &mut Audio, cx| {
                audio.schedule_output_close(sound_duration, cx);
            });
        });

        let total_delay = sound_duration + IDLE_OUTPUT_TIMEOUT;
        cx.background_executor
            .advance_clock(total_delay - Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.global::<Audio>().output_close_task.is_some()));

        cx.background_executor
            .advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.global::<Audio>().output_close_task.is_none());
            assert!(cx.global::<Audio>().output_close_deadline.is_none());
        });
    }

    #[gpui::test]
    fn test_schedule_output_close_preserves_later_deadline_and_extends_on_new_sound(
        cx: &mut TestAppContext,
    ) {
        let long_sound = Duration::from_secs(2);
        let short_sound = Duration::from_millis(300);

        cx.update(|cx| {
            cx.update_default_global(|audio: &mut Audio, cx| {
                audio.schedule_output_close(long_sound, cx);
            });
        });

        cx.background_executor
            .advance_clock(Duration::from_millis(200));
        cx.update(|cx| {
            cx.update_default_global(|audio: &mut Audio, cx| {
                audio.schedule_output_close(short_sound, cx);
            });
        });

        // Shorter overlapping sound must not shorten the earlier deadline.
        cx.background_executor
            .advance_clock(short_sound + IDLE_OUTPUT_TIMEOUT);
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.global::<Audio>().output_close_task.is_some()));

        // A new sound before the deadline extends it and cancels the previous timer.
        cx.update(|cx| {
            cx.update_default_global(|audio: &mut Audio, cx| {
                audio.schedule_output_close(long_sound, cx);
            });
        });

        cx.background_executor
            .advance_clock(long_sound + IDLE_OUTPUT_TIMEOUT - Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.global::<Audio>().output_close_task.is_some()));

        cx.background_executor
            .advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.global::<Audio>().output_close_task.is_none()));
    }

    #[gpui::test]
    fn test_schedule_output_close_cancelled_by_end_call(cx: &mut TestAppContext) {
        let sound_duration = Duration::from_secs(1);
        cx.update(|cx| {
            cx.update_default_global(|audio: &mut Audio, cx| {
                audio.schedule_output_close(sound_duration, cx);
            });
        });

        cx.update(Audio::end_call);
        cx.update(|cx| {
            assert!(cx.global::<Audio>().output_close_task.is_none());
            assert!(cx.global::<Audio>().output_close_deadline.is_none());
        });

        let callback = cx.update(install_output_error_handler);
        cx.background_executor
            .advance_clock(sound_duration + IDLE_OUTPUT_TIMEOUT);
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.global::<Audio>().output_error_task.is_some()));
        drop(callback);
        cx.update(Audio::end_call);
    }

    fn install_output_error_handler(cx: &mut App) -> impl FnMut(Error) + Send + 'static + use<> {
        let (callback, task) = output_error_handler(cx);
        cx.update_default_global(|audio: &mut Audio, _cx| {
            audio.output_error_task = Some(task);
        });
        callback
    }
}
