//! Docker connections: which daemon the `docker` command line tool talks to.

use anyhow::{Result, bail};
use std::path::Path;
use std::process::Command;

/// Which daemon a docker command talks to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DockerEndpoint {
    /// Whatever the CLI is configured for (`DOCKER_HOST`, the current context).
    #[default]
    Default,
    /// A local daemon socket, e.g. `/var/run/docker.sock` (or a `npipe://` URL on Windows).
    Socket { path: String },
    /// A remote daemon, e.g. `tcp://build:2376` or `ssh://me@build`; with TLS when
    /// `tls_cert_dir` holds `ca.pem`, `cert.pem` and `key.pem`.
    Tcp {
        host: String,
        tls_cert_dir: Option<String>,
    },
    /// A named `docker context`.
    Context { name: String },
}

impl DockerEndpoint {
    /// Global CLI options selecting this endpoint (before the subcommand).
    pub fn global_args(&self) -> Vec<String> {
        match self {
            Self::Default => Vec::new(),
            Self::Socket { path } => {
                let path = path.trim();
                let url = if path.contains("://") {
                    path.to_owned()
                } else {
                    format!("unix://{path}")
                };
                vec!["--host".into(), url]
            }
            Self::Tcp { host, tls_cert_dir } => {
                let host = host.trim();
                let url = if host.contains("://") {
                    host.to_owned()
                } else {
                    format!("tcp://{host}")
                };
                let mut args = vec!["--host".into(), url];
                if let Some(dir) = tls_cert_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                {
                    let file =
                        |name: &str| Path::new(dir).join(name).to_string_lossy().into_owned();
                    args.extend([
                        "--tlsverify".into(),
                        "--tlscacert".into(),
                        file("ca.pem"),
                        "--tlscert".into(),
                        file("cert.pem"),
                        "--tlskey".into(),
                        file("key.pem"),
                    ]);
                }
                args
            }
            Self::Context { name } => vec!["--context".into(), name.trim().to_owned()],
        }
    }

    /// Adds the global options to `cmd`; an explicit endpoint also drops the
    /// inherited `DOCKER_HOST` / `DOCKER_CONTEXT`, which would conflict.
    pub(crate) fn apply(&self, cmd: &mut Command) {
        if *self != Self::Default {
            cmd.env_remove("DOCKER_HOST")
                .env_remove("DOCKER_CONTEXT")
                .env_remove("DOCKER_TLS_VERIFY");
        }
        cmd.args(self.global_args());
    }

    pub fn validate(&self) -> Result<()> {
        let empty = match self {
            Self::Default => false,
            Self::Socket { path } => path.trim().is_empty(),
            Self::Tcp { host, .. } => host.trim().is_empty(),
            Self::Context { name } => name.trim().is_empty() || name.trim().starts_with('-'),
        };
        if empty {
            bail!("The Docker connection needs a socket, a host or a context.")
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_args() {
        assert!(DockerEndpoint::Default.global_args().is_empty());
        assert_eq!(
            DockerEndpoint::Socket {
                path: "/var/run/docker.sock".into()
            }
            .global_args(),
            ["--host", "unix:///var/run/docker.sock"]
        );
        let tls = DockerEndpoint::Tcp {
            host: "build:2376".into(),
            tls_cert_dir: Some("/certs".into()),
        }
        .global_args();
        assert_eq!(tls[..3], ["--host", "tcp://build:2376", "--tlsverify"]);
        assert!(
            tls.contains(
                &Path::new("/certs")
                    .join("key.pem")
                    .to_string_lossy()
                    .into_owned()
            )
        );
        assert_eq!(
            DockerEndpoint::Tcp {
                host: "ssh://me@box".into(),
                tls_cert_dir: Some(" ".into())
            }
            .global_args(),
            ["--host", "ssh://me@box"]
        );
        assert_eq!(
            DockerEndpoint::Context {
                name: "orbstack".into()
            }
            .global_args(),
            ["--context", "orbstack"]
        );
        assert!(
            DockerEndpoint::Context { name: "--x".into() }
                .validate()
                .is_err()
        );
    }
}
