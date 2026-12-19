//! The text format of the `TeamSpeak` server query

use std::{collections::HashMap, str::FromStr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record(HashMap<String, String>);

impl Record {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn number<T: FromStr>(&self, key: &str) -> Option<T> {
        self.text(key)?.parse().ok()
    }
}

pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        let replacement = match c {
            '\\' => r"\\",
            '/' => r"\/",
            ' ' => r"\s",
            '|' => r"\p",
            '\x07' => r"\a",
            '\x08' => r"\b",
            '\x0c' => r"\f",
            '\n' => r"\n",
            '\r' => r"\r",
            '\t' => r"\t",
            '\x0b' => r"\v",
            _ => {
                escaped.push(c);
                continue;
            }
        };
        escaped.push_str(replacement);
    }
    escaped
}

pub fn unescape(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            unescaped.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => unescaped.push(' '),
            Some('p') => unescaped.push('|'),
            Some('a') => unescaped.push('\x07'),
            Some('b') => unescaped.push('\x08'),
            Some('f') => unescaped.push('\x0c'),
            Some('n') => unescaped.push('\n'),
            Some('r') => unescaped.push('\r'),
            Some('t') => unescaped.push('\t'),
            Some('v') => unescaped.push('\x0b'),
            Some(other) => unescaped.push(other),
            None => unescaped.push('\\'),
        }
    }
    unescaped
}

/// Parses `a=1 b=x|a=2 b=y`
pub fn parse_records(line: &str) -> Vec<Record> {
    line.split('|')
        .map(|record| {
            let fields = record
                .split(' ')
                .filter(|field| !field.is_empty())
                .map(|field| {
                    let (key, value) = field.split_once('=').unwrap_or((field, ""));
                    (key.to_owned(), unescape(value))
                })
                .collect();
            Record(fields)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_can_be_reversed() {
        let text = "a/b | c\\s \t\r\n\x07\x08\x0b\x0c ü=😎";

        assert!(!escape(text).contains([' ', '|', '\n', '\r']));
        assert_eq!(unescape(&escape(text)), text);
    }

    #[test]
    fn parses_records() {
        let records = parse_records(
            r"clid=1 client_nickname=Foo\sBar\p1 client_away_message|clid=2 client_nickname=a=b",
        );

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].number::<u32>("clid"), Some(1));
        assert_eq!(records[0].text("client_nickname"), Some("Foo Bar|1"));
        assert_eq!(records[0].text("client_away_message"), Some(""));
        assert_eq!(records[1].text("client_nickname"), Some("a=b"));
        assert_eq!(records[1].text("missing"), None);
    }
}
