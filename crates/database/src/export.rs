//! Rows as CSV, JSON or SQL inserts.

use crate::{
    DbDriver, ResultColumn,
    sql::{binary_column, hex_digits, quote_ident, quote_literal},
};
use std::collections::HashSet;

/// Rows whose cells tell whether a column without a type holds numbers.
const SAMPLE_ROWS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    SqlInserts,
}

impl ExportFormat {
    pub const ALL: [Self; 3] = [Self::Csv, Self::Json, Self::SqlInserts];

    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::SqlInserts => "SQL Inserts",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::SqlInserts => "sql",
        }
    }
}

pub struct ExportData<'a> {
    pub driver: DbDriver,
    pub columns: &'a [ResultColumn],
    pub rows: Vec<&'a [Option<String>]>,
    /// The table as statements name it, quoted (see [`crate::sql::qualified`]).
    pub target: String,
}

/// The parts of a decimal number: sign, digits, fraction, exponent (with its `e`).
fn decimal(text: &str) -> Option<(bool, &str, &str, &str)> {
    let is_negative = text.starts_with('-');
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = digits.split_at(digits.find(['e', 'E']).unwrap_or(digits.len()));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let power = exponent
        .get(1..)
        .map(|power| power.strip_prefix(['+', '-']).unwrap_or(power));
    let is_number = is_digits(whole)
        && is_digits(fraction)
        && !(whole.is_empty() && fraction.is_empty())
        && power.is_none_or(|power| !power.is_empty() && is_digits(power))
        && text.parse::<f64>().is_ok_and(f64::is_finite);
    is_number.then_some((is_negative, whole, fraction, exponent))
}

/// Numeric text as a JSON number with its exact value, which a floating-point number may not hold.
fn json_number(text: &str) -> Option<String> {
    let (is_negative, whole, fraction, exponent) = decimal(text.trim())?;
    let whole = whole.trim_start_matches('0');
    if whole.is_empty() && fraction.bytes().all(|digit| digit == b'0') {
        return Some("0".into());
    }
    let sign = if is_negative { "-" } else { "" };
    let whole = if whole.is_empty() { "0" } else { whole };
    let point = if fraction.is_empty() { "" } else { "." };
    Some(format!("{sign}{whole}{point}{fraction}{exponent}"))
}

/// Whether a column holds numbers: by its type, else when every cell of `sample` is one.
pub fn is_numeric_column<'a>(
    type_name: &str,
    sample: impl Iterator<Item = Option<&'a str>>,
) -> bool {
    const NUMERIC: [&str; 9] = [
        "int", "num", "dec", "real", "float", "double", "money", "serial", "fixed",
    ];
    let type_name = type_name.to_ascii_lowercase();
    if !matches!(type_name.as_str(), "" | "null" | "unknown") {
        return NUMERIC.iter().any(|part| type_name.contains(part))
            && !["enum", "point", "interval", "["]
                .iter()
                .any(|part| type_name.contains(part));
    }
    let mut values = sample.flatten().peekable();
    values.peek().is_some() && values.all(|value| decimal(value).is_some())
}

/// RFC 4180: NULL is an empty field.
fn csv_record<'a>(cells: impl Iterator<Item = &'a str>, output: &mut String) {
    let start = output.len();
    for (index, cell) in cells.enumerate() {
        if index > 0 {
            output.push(',');
        }
        if cell.contains(['"', ',', '\t', '\r', '\n']) {
            output.push('"');
            output.push_str(&cell.replace('"', "\"\""));
            output.push('"');
        } else {
            output.push_str(cell);
        }
    }
    // An empty line would be no record at all.
    if output.len() == start {
        output.push_str("\"\"");
    }
}

fn json_string(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

pub fn export(format: ExportFormat, data: &ExportData) -> String {
    let numeric: Vec<bool> = data
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let sample = data
                .rows
                .iter()
                .take(SAMPLE_ROWS)
                .map(|row| row.get(index).and_then(Option::as_deref));
            is_numeric_column(&column.type_name, sample)
        })
        .collect();
    let columns = || data.columns.iter().zip(&numeric).enumerate();
    let mut output = String::new();
    match format {
        ExportFormat::Csv => {
            csv_record(
                data.columns.iter().map(|column| column.name.as_str()),
                &mut output,
            );
            for row in &data.rows {
                output.push_str("\r\n");
                csv_record(
                    row.iter().map(|cell| cell.as_deref().unwrap_or_default()),
                    &mut output,
                );
            }
        }
        ExportFormat::Json => {
            // An object has each name once: the last column of a name wins.
            let mut names = HashSet::new();
            let mut members: Vec<_> = columns()
                .rev()
                .filter(|(_, (column, _))| names.insert(column.name.as_str()))
                .collect();
            members.reverse();
            output.push('[');
            for (row_index, row) in data.rows.iter().enumerate() {
                output.push_str(if row_index > 0 { ",\n  {" } else { "\n  {" });
                for (position, (index, (column, is_numeric))) in members.iter().enumerate() {
                    let value = match row.get(*index).and_then(Option::as_deref) {
                        None => "null".to_owned(),
                        Some(text) => json_number(text)
                            .filter(|_| **is_numeric)
                            .unwrap_or_else(|| json_string(text)),
                    };
                    let separator = if position > 0 { "," } else { "" };
                    output.push_str(&format!(
                        "{separator}\n    {}: {value}",
                        json_string(&column.name)
                    ));
                }
                output.push_str(if members.is_empty() { "}" } else { "\n  }" });
            }
            output.push_str(if data.rows.is_empty() { "]" } else { "\n]" });
        }
        ExportFormat::SqlInserts => {
            let names: Vec<String> = data
                .columns
                .iter()
                .map(|column| quote_ident(data.driver, &column.name))
                .collect();
            for (row_index, row) in data.rows.iter().enumerate() {
                let values: Vec<String> = columns()
                    .map(|(index, (column, is_numeric))| {
                        let Some(value) = row.get(index).and_then(Option::as_deref) else {
                            return "NULL".to_owned();
                        };
                        if *is_numeric && decimal(value).is_some() {
                            return value.to_owned();
                        }
                        match hex_digits(value) {
                            Some(digits) if binary_column(data.driver, &column.type_name) => {
                                format!("X'{digits}'")
                            }
                            _ => quote_literal(data.driver, value),
                        }
                    })
                    .collect();
                if row_index > 0 {
                    output.push('\n');
                }
                output.push_str(&format!(
                    "INSERT INTO {} ({}) VALUES ({});",
                    data.target,
                    names.join(", "),
                    values.join(", ")
                ));
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(
        format: ExportFormat,
        driver: DbDriver,
        columns: &[(&str, &str)],
        rows: &[&[Option<&str>]],
    ) -> String {
        let columns: Vec<_> = columns
            .iter()
            .map(|(name, type_name)| ResultColumn {
                name: (*name).into(),
                type_name: (*type_name).into(),
            })
            .collect();
        let rows: Vec<Vec<Option<String>>> = rows
            .iter()
            .map(|row| row.iter().map(|cell| cell.map(str::to_owned)).collect())
            .collect();
        let data = ExportData {
            driver,
            columns: &columns,
            rows: rows.iter().map(Vec::as_slice).collect(),
            target: quote_ident(driver, "t"),
        };
        export(format, &data)
    }

    fn json(value: &str, type_name: &str) -> String {
        write(
            ExportFormat::Json,
            DbDriver::Postgres,
            &[("value", type_name)],
            &[&[Some(value)]],
        )
    }

    #[test]
    fn json_keeps_numbers_exact() {
        for value in [
            "9007199254740993",
            "18446744073709551615",
            "-1.0000000000000000002",
            "0.10000000000000000000000000001",
            "1e-400",
            "1.0000000000000000002E+100",
        ] {
            assert_eq!(
                json(value, "NUMERIC"),
                format!("[\n  {{\n    \"value\": {value}\n  }}\n]")
            );
        }
        for (value, expected) in [
            ("+9007199254740993", "9007199254740993"),
            ("-09223372036854775807", "-9223372036854775807"),
            (".0000000000000000001", "0.0000000000000000001"),
            ("0001.", "1"),
            ("+001.25e-003", "1.25e-003"),
            ("-000.000e99999", "0"),
        ] {
            assert_eq!(
                json(value, "NUMERIC"),
                format!("[\n  {{\n    \"value\": {expected}\n  }}\n]")
            );
        }
        for value in [
            "NaN",
            "Infinity",
            "1e400",
            "1e",
            "0,\"injected\":true",
            "1\n2",
            "0x10",
            "",
        ] {
            let parsed: serde_json::Value = serde_json::from_str(&json(value, "NUMERIC")).unwrap();
            assert_eq!(parsed[0]["value"], value);
        }
        for type_name in ["TEXT", "enum('1')", "POINT", "INTERVAL", "INT4[]"] {
            let parsed: serde_json::Value = serde_json::from_str(&json("1", type_name)).unwrap();
            assert_eq!(parsed[0]["value"], "1", "{type_name}");
        }
        assert!(json("7", "").contains("\"value\": 7"));
    }

    #[test]
    fn json_escapes_text_and_keeps_the_last_of_two_columns() {
        let columns = [("a\"\n", "TEXT"), ("empty", "NUMERIC"), ("a\"\n", "TEXT")];
        let text = write(
            ExportFormat::Json,
            DbDriver::Sqlite,
            &columns,
            &[&[Some("x"), None, Some("\t\"\u{0}")]],
        );
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!([{"a\"\n": "\t\"\u{0}", "empty": null}])
        );
        assert_eq!(text.matches("a\\\"\\n").count(), 1);
        assert_eq!(
            write(ExportFormat::Json, DbDriver::Sqlite, &columns, &[]),
            "[]"
        );
    }

    #[test]
    fn csv_quotes_what_it_must() {
        let rows: &[&[Option<&str>]] = &[&[Some("1"), Some("a,\"b\"\r\n")], &[None, Some("")]];
        let text = write(
            ExportFormat::Csv,
            DbDriver::Sqlite,
            &[("id", "INT"), ("note", "TEXT")],
            rows,
        );
        assert_eq!(text, "id,note\r\n1,\"a,\"\"b\"\"\r\n\"\r\n,");
        assert_eq!(
            write(
                ExportFormat::Csv,
                DbDriver::Sqlite,
                &[("id", "INT")],
                &[&[None]]
            ),
            "id\r\n\"\""
        );
    }

    #[test]
    fn inserts_write_literals_of_the_dialect() {
        let columns = [("id", "INTEGER"), ("na\"me", "TEXT"), ("data", "BLOB")];
        let rows: &[&[Option<&str>]] = &[
            &[Some("2"), Some("O'Hara\\"), Some("0xCAFE")],
            &[Some("0x10"), None, Some("0xCAF")],
        ];
        assert_eq!(
            write(ExportFormat::SqlInserts, DbDriver::Sqlite, &columns, rows),
            "INSERT INTO \"t\" (\"id\", \"na\"\"me\", \"data\") VALUES (2, 'O''Hara\\', X'CAFE');\n\
             INSERT INTO \"t\" (\"id\", \"na\"\"me\", \"data\") VALUES ('0x10', NULL, '0xCAF');"
        );
        let text = write(ExportFormat::SqlInserts, DbDriver::Mysql, &columns, rows);
        assert!(
            text.starts_with(
                "INSERT INTO `t` (`id`, `na\"me`, `data`) VALUES (2, 'O''Hara\\\\', X'CAFE');"
            ),
            "{text}"
        );
    }
}
