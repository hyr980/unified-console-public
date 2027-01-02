// SPDX-License-Identifier: GPL-3.0-only
//! 阶段 5 适配层使用的最小 JSON 编解码，避免改变 crate 依赖。

use std::collections::BTreeMap;
use std::fmt;

pub const MAX_REQUEST_BYTES: usize = 1_048_576;
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(m) => m.get(key),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Number(n) => n.parse().ok(),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(n) => n.parse::<f64>().ok().filter(|v| v.is_finite()),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn set(&mut self, key: &str, value: impl Into<Json>) {
        if let Json::Object(m) = self {
            m.insert(key.to_string(), value.into());
        }
    }
    pub fn at(&self, path: &str) -> &Json {
        path.split('.')
            .fold(self, |v, k| v.get(k).unwrap_or(&Json::Null))
    }
}

macro_rules! from_impl {
    ($($t:ty => |$x:ident| $e:expr),* $(,)?) => {
        $(impl From<$t> for Json {
            fn from($x: $t) -> Self { $e }
        })*
    };
}
from_impl!(
    &str => |x| Json::String(x.to_string()),
    String => |x| Json::String(x),
    &String => |x| Json::String(x.clone()),
    bool => |x| Json::Bool(x),
    i64 => |x| Json::Number(x.to_string()),
    usize => |x| Json::Number(x.to_string()),
    f64 => |x| if x.is_finite() { Json::Number(format!("{:?}", x)) } else { Json::Null },
    Vec<Json> => |x| Json::Array(x),
);

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(v: Option<T>) -> Self {
        v.map(Into::into).unwrap_or(Json::Null)
    }
}

macro_rules! obj {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = std::collections::BTreeMap::<String, $crate::compat::json::Json>::new();
        $(m.insert(String::from($k), $crate::compat::json::Json::from($v));)*
        $crate::compat::json::Json::Object(m)
    }};
}
pub(crate) use obj;

fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Json::Null => f.write_str("null"),
            Json::Bool(b) => write!(f, "{}", b),
            Json::Number(n) => f.write_str(n),
            Json::String(s) => {
                let mut out = String::new();
                quote(s, &mut out);
                f.write_str(&out)
            }
            Json::Array(a) => {
                f.write_str("[")?;
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    write!(f, "{}", v)?;
                }
                f.write_str("]")
            }
            Json::Object(m) => {
                f.write_str("{")?;
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    let mut out = String::new();
                    quote(k, &mut out);
                    write!(f, "{}:{}", out, v)?;
                }
                f.write_str("}")
            }
        }
    }
}

pub fn parse(input: &str) -> Result<Json, String> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("request too large".into());
    }
    let mut p = Parser {
        b: input.as_bytes(),
        i: 0,
    };
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() {
        return Err("trailing characters after JSON".into());
    }
    Ok(v)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

type P<T> = Result<T, String>;

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn value(&mut self, depth: usize) -> P<Json> {
        if depth > MAX_DEPTH {
            return Err("JSON nesting too deep".into());
        }
        self.ws();
        match self.peek() {
            Some(b'{') => {
                self.i += 1;
                let mut m = BTreeMap::new();
                self.ws();
                if self.eat(b'}') {
                    return Ok(Json::Object(m));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    if !self.eat(b':') {
                        return Err("expected ':'".into());
                    }
                    let v = self.value(depth + 1)?;
                    if m.insert(k, v).is_some() {
                        return Err("duplicate JSON key".into());
                    }
                    self.ws();
                    if self.eat(b'}') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err("expected ',' or '}'".into());
                    }
                }
                Ok(Json::Object(m))
            }
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.eat(b']') {
                    return Ok(Json::Array(a));
                }
                loop {
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    if self.eat(b']') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err("expected ',' or ']'".into());
                    }
                }
                Ok(Json::Array(a))
            }
            Some(b'"') => self.string().map(Json::String),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err("invalid JSON".into()),
        }
    }
    fn literal(&mut self, s: &str, v: Json) -> P<Json> {
        if self.b[self.i..].starts_with(s.as_bytes()) {
            self.i += s.len();
            Ok(v)
        } else {
            Err("invalid JSON literal".into())
        }
    }
    fn digits(&mut self) -> P<()> {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if start == self.i {
            Err("invalid JSON number".into())
        } else {
            Ok(())
        }
    }
    fn number(&mut self) -> P<Json> {
        let start = self.i;
        self.eat(b'-');
        if !self.eat(b'0') {
            self.digits()?;
        }
        if self.eat(b'.') {
            self.digits()?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            self.digits()?;
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).map_err(|_| "invalid JSON number")?;
        Ok(Json::Number(s.to_string()))
    }
    fn hex4(&mut self) -> P<u32> {
        let end = self.i + 4;
        let slice = self.b.get(self.i..end).ok_or("invalid unicode escape")?;
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return Err("invalid unicode escape".into());
        }
        let s = std::str::from_utf8(slice).map_err(|_| "invalid unicode escape")?;
        self.i = end;
        u32::from_str_radix(s, 16).map_err(|_| "invalid unicode escape".into())
    }
    fn string(&mut self) -> P<String> {
        if !self.eat(b'"') {
            return Err("expected JSON string".into());
        }
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or("unterminated JSON string")?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| "invalid UTF-8".into()),
                b'\\' => {
                    let e = self.peek().ok_or("unterminated escape")?;
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{0008}',
                        b'f' => '\u{000c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xd800..=0xdbff).contains(&cp) {
                                if !self.eat(b'\\') || !self.eat(b'u') {
                                    return Err("invalid surrogate pair".into());
                                }
                                let low = self.hex4()?;
                                if !(0xdc00..=0xdfff).contains(&low) {
                                    return Err("invalid surrogate pair".into());
                                }
                                cp = 0x10000 + ((cp - 0xd800) << 10) + (low - 0xdc00);
                            }
                            char::from_u32(cp).ok_or("invalid unicode escape")?
                        }
                        _ => return Err("invalid escape".into()),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c if c < 0x20 => return Err("control character in JSON string".into()),
                c => out.push(c),
            }
        }
    }
}
