/// Marks an event that is worth a name. Nothing is recorded or sent anywhere.
///
/// ```
/// # let url = "https://example.com";
/// telemetry::event!("Keymap Changed", version = "1.0.0");
/// telemetry::event!("Documentation Viewed", url, source = "Extension Upsell");
/// ```
#[macro_export]
macro_rules! event {
    ($name:expr $(, $key:ident $(= $value:expr)?)* $(,)?) => {{
        // Never runs, so that call sites cost nothing while their arguments still count as used.
        if false {
            let _ = &$name;
            $( let _ = &$crate::serialize_property!($key $(= $value)?); )*
        }
    }};
}

#[macro_export]
macro_rules! serialize_property {
    ($key:ident) => {
        $key
    };
    ($key:ident = $value:expr) => {
        $value
    };
}
