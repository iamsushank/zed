//! Builds the HTTP client that sends requests.

use crate::{Error, Result};
use std::time::Duration;

/// A client that sends through `proxy`, or through the proxy of the system when there is none.
///
/// Redirects are off because `exec` follows them by hand. That is what lets a `POST` stay a `POST`
/// on a 301/302, keeps credentials away from other hosts, and puts the redirect chain into the
/// response.
pub fn build(proxy: Option<&str>, user_agent: &str) -> Result<reqwest::Client> {
    // `localhost` is tried on IPv4 first: development servers usually listen there. Ports come
    // from the URL.
    let loopback = [
        std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)),
        std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
    ];
    let mut builder = reqwest::Client::builder()
        .use_preconfigured_tls(http_client_tls::tls_config())
        .redirect_policy(reqwest::redirect::Policy::none())
        .resolve_to_addrs("localhost", &loopback)
        .connect_timeout(Duration::from_secs(30))
        .user_agent(user_agent);
    if let Some(proxy) = proxy {
        let proxy: reqwest::Url = proxy
            .parse()
            .map_err(|error| Error::invalid(format!("invalid proxy setting: {error}")))?;
        // A proxy elsewhere cannot reach the servers of this machine.
        let proxy = reqwest::Proxy::custom(move |url| (!is_loopback(url)).then(|| proxy.clone()));
        builder = builder.proxy(proxy.no_proxy(reqwest::NoProxy::from_env()));
    }
    builder
        .build()
        .map_err(|error| Error::internal(format!("HTTP client: {}", describe(&error))))
}

fn is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host.ends_with(".localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

/// `url`, with `http://` in front unless it starts with a scheme: a `://` later
/// on (`localhost:8080/login?next=http://…`) does not count.
pub(crate) fn with_scheme(url: &str) -> String {
    let has_scheme = url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    if has_scheme {
        url.to_owned()
    } else {
        format!("http://{url}")
    }
}

/// An error with its causes ("error sending request: … connection refused"), so
/// messages surfaced to the user keep the step that actually failed.
pub fn describe(e: &(dyn std::error::Error + 'static)) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let s_msg = s.to_string();
        if !msg.contains(&s_msg) {
            msg.push_str(": ");
            msg.push_str(&s_msg);
        }
        source = s.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct ConnectRefused;
    impl std::fmt::Display for ConnectRefused {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "tcp connect error: connection refused 127.0.0.1:55134")
        }
    }
    impl std::error::Error for ConnectRefused {}

    #[derive(Debug)]
    struct WrappedRequest {
        source: ConnectRefused,
    }
    impl std::fmt::Display for WrappedRequest {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "error sending request for url (https://example.test/latest.json)"
            )
        }
    }
    impl std::error::Error for WrappedRequest {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.source)
        }
    }

    #[test]
    fn describe_keeps_the_causes_behind_a_wrapped_error() {
        let error = WrappedRequest {
            source: ConnectRefused,
        };
        assert_eq!(
            describe(&error),
            "error sending request for url (https://example.test/latest.json): \
             tcp connect error: connection refused 127.0.0.1:55134"
        );
    }

    #[test]
    fn describe_of_an_error_without_causes_is_unchanged() {
        assert_eq!(
            describe(&ConnectRefused),
            "tcp connect error: connection refused 127.0.0.1:55134"
        );
    }

    #[test]
    fn servers_of_this_machine_are_reached_without_the_proxy() {
        for (url, expected) in [
            ("http://localhost:8080/", true),
            ("http://api.localhost/", true),
            ("http://127.0.0.1:1/", true),
            ("http://[::1]:1/", true),
            ("http://localhost.example.com/", false),
            ("http://10.0.0.1/", false),
        ] {
            assert_eq!(is_loopback(&url.parse().unwrap()), expected, "{url}");
        }
    }
}
