// SPDX-License-Identifier: Apache-2.0
//! A minimal JSON writer for the event payload, so the crate needs no serde.

use std::fmt::Write;

/// A JSON value, as much of one as the payload needs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Int(i64),
    Str(String),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn obj(pairs: Vec<(&str, Json)>) -> Json {
        Json::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub(crate) fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }

    pub(crate) fn write(&self) -> String {
        let mut out = String::with_capacity(512);
        self.write_into(&mut out);
        out
    }

    fn write_into(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Int(n) => {
                let _ = write!(out, "{n}");
            }
            Json::Str(s) => string(out, s),
            Json::Obj(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    string(out, k);
                    out.push(':');
                    v.write_into(out);
                }
                out.push('}');
            }
        }
    }
}

fn string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_json_requires() {
        assert_eq!(Json::str("a\"b\\c\n\td\u{1}").write(), "\"a\\\"b\\\\c\\n\\td\\u0001\"");
        assert_eq!(Json::str("café ✓").write(), "\"café ✓\"");
    }

    #[test]
    fn writes_nested_values() {
        let v = Json::obj(vec![("n", Json::Int(3)), ("none", Json::Null), ("o", Json::obj(vec![("s", Json::str("x"))]))]);
        assert_eq!(v.write(), "{\"n\":3,\"none\":null,\"o\":{\"s\":\"x\"}}");
    }
}
