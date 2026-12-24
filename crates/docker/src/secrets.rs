//! Hides what looks like a secret in what docker reports, until the user asks to see it.

use regex::{Captures, Regex};
use serde_json::Value;
use std::borrow::Cow;
use std::sync::LazyLock;

pub const MASK: &str = "••••••••";

const SECRET_WORDS: &str =
    "pass|pwd|secret|token|credential|api_?key|private|_key|-key|auth|salt|dsn|cookie|signature";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| regex(&format!("(?i-u)(?:{SECRET_WORDS})")));
/// The password in `scheme://user:password@host`.
static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| regex(r"(://[^/\s:@]*:)([^\s@]+)(@)"));
/// `NAME=value`, `name: value` and `--name value` with a name that looks like a secret's.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r#"(?i)((?:--[\w.-]*(?:{SECRET_WORDS})[\w.-]*(?:\s+|=))|(?:[\w.-]*(?:{SECRET_WORDS})[\w.-]*["']?\s*[=:]\s*))("[^"]*"|'[^']*'|[^\s;&,"']+)"#
    ))
});
static SECRET_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?-u:\b)(?:gh[pousr]_[0-9A-Za-z]{16,}|github_pat_[0-9A-Za-z_]{16,}|glpat-[0-9A-Za-z_-]{16,}|xox[a-z]-[0-9A-Za-z-]{10,}|sk-[0-9A-Za-z_-]{16,}|AKIA[0-9A-Z]{12,}|eyJ[0-9A-Za-z_-]{8,}\.[0-9A-Za-z_.-]+)",
    )
});

pub fn is_secret_name(name: &str) -> bool {
    SECRET_NAME.is_match(name) || name.eq_ignore_ascii_case("key")
}

/// Masks secrets inside free text such as a command line.
pub fn mask_text(text: &str) -> String {
    let text = URL_PASSWORD.replace_all(text, |captures: &Captures| {
        format!("{}{MASK}{}", &captures[1], &captures[3])
    });
    let text = ASSIGNMENT.replace_all(&text, |captures: &Captures| {
        format!("{}{MASK}", &captures[1])
    });
    let text = SECRET_VALUE.replace_all(&text, MASK);
    if text.contains("-----BEGIN") {
        MASK.to_owned()
    } else {
        text.into_owned()
    }
}

/// The value to show for the environment variable or label `name`.
pub fn mask_value<'a>(name: &str, value: &'a str) -> Cow<'a, str> {
    if value.is_empty() {
        return Cow::Borrowed(value);
    }
    if is_secret_name(name) {
        return Cow::Borrowed(MASK);
    }
    let masked = mask_text(value);
    if masked == value {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(masked)
    }
}

/// Masks secrets in the output of `docker inspect`.
pub fn mask_inspection(value: &mut Value) {
    mask_json(None, value);
}

fn mask_json(name: Option<&str>, value: &mut Value) {
    match value {
        Value::String(text) => {
            let masked = match name {
                Some("Env") => mask_assignment(text),
                Some(name) => mask_value(name, text).into_owned(),
                None => mask_text(text),
            };
            *text = masked;
        }
        Value::Array(items) => {
            let mut follows_secret_option = false;
            for item in items {
                if let Value::String(text) = item {
                    let is_secret_option =
                        text.starts_with('-') && !text.contains('=') && is_secret_name(text);
                    if follows_secret_option && !text.starts_with('-') {
                        *text = MASK.to_owned();
                    } else {
                        mask_json(name, item);
                    }
                    follows_secret_option = is_secret_option;
                } else {
                    follows_secret_option = false;
                    mask_json(name, item);
                }
            }
        }
        Value::Object(fields) => {
            for (name, value) in fields {
                mask_json(Some(name), value);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn mask_assignment(text: &str) -> String {
    match text.split_once('=') {
        Some((name, value)) => format!("{name}={}", mask_value(name, value)),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn values_of_secret_names_are_masked() {
        for name in [
            "POSTGRES_PASSWORD",
            "MYSQL_PWD",
            "API_KEY",
            "apikey",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "Key",
        ] {
            assert_eq!(mask_value(name, "x"), MASK, "{name}");
        }
        assert_eq!(mask_value("PATH", "/usr/bin:/bin"), "/usr/bin:/bin");
        assert_eq!(mask_value("PORT", "8080"), "8080");
        assert_eq!(mask_value("PASSWORD", ""), "");
    }

    #[test]
    fn secrets_in_other_values_are_masked() {
        assert_eq!(
            mask_value("DATABASE_URL", "postgres://app:hunter2@db:5432/shop"),
            format!("postgres://app:{MASK}@db:5432/shop")
        );
        assert_eq!(
            mask_value("CONNECTION", "Server=db;Password=hunter2;Port=1"),
            format!("Server=db;Password={MASK};Port=1")
        );
        assert_eq!(mask_value("X", "ghp_0123456789abcdefghij"), MASK);
        assert_eq!(mask_value("PEM", "-----BEGIN RSA KEY-----\nabc"), MASK);
    }

    #[test]
    fn command_lines_are_masked() {
        assert_eq!(
            mask_text("redis-server --requirepass hunter2 --port 1"),
            format!("redis-server --requirepass {MASK} --port 1")
        );
        assert_eq!(
            mask_text("ARG NPM_TOKEN=abc RUN echo hi"),
            format!("ARG NPM_TOKEN={MASK} RUN echo hi")
        );
        assert_eq!(
            mask_text("COPY . /app # buildkit"),
            "COPY . /app # buildkit"
        );
    }

    #[test]
    fn inspections_are_masked() {
        let mut inspection = json!({
            "Id": "abc",
            "State": { "Running": true, "ExitCode": 0 },
            "Args": ["--password", "hunter2", "--port", "1"],
            "Config": {
                "Env": ["POSTGRES_PASSWORD=hunter2", "PATH=/bin", "URL=http://a:hunter2@b"],
                "Cmd": ["sh", "-c", "TOKEN=hunter2 run"],
                "Labels": { "api_key": "hunter2", "team": "shop" }
            }
        });
        mask_inspection(&mut inspection);
        assert!(!inspection.to_string().contains("hunter2"), "{inspection}");
        assert_eq!(inspection["Config"]["Env"][1], "PATH=/bin");
        assert_eq!(inspection["Config"]["Labels"]["team"], "shop");
        assert_eq!(inspection["Args"][3], "1");
        assert_eq!(inspection["State"]["Running"], true);
    }
}
