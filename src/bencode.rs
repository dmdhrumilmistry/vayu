//! Zero-copy bencode decoder with hard limits on nesting depth and node count,
//! so hostile input cannot exhaust the stack or memory.

use crate::error::{bail, Result};

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Vec<(&'a [u8], Value<'a>)>),
}

impl<'a> Value<'a> {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&'a [u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Value<'a>]> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }

    /// Looks up `key` if this value is a dictionary.
    pub fn get(&self, key: &[u8]) -> Option<&Value<'a>> {
        match self {
            Value::Dict(d) => d.iter().find(|(k, _)| *k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn int(&self, key: &[u8]) -> Option<i64> {
        self.get(key).and_then(Value::as_int)
    }

    pub fn bytes(&self, key: &[u8]) -> Option<&'a [u8]> {
        self.get(key).and_then(Value::as_bytes)
    }
}

struct Parser<'a> {
    buf: &'a [u8],
    pos: usize,
    nodes: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Result<u8> {
        match self.buf.get(self.pos) {
            Some(b) => Ok(*b),
            None => bail!("bencode: unexpected end of input"),
        }
    }

    fn int_until(&mut self, end: u8) -> Result<i64> {
        let start = self.pos;
        while self.peek()? != end {
            self.pos += 1;
            if self.pos - start > 20 {
                bail!("bencode: integer too long");
            }
        }
        let text = std::str::from_utf8(&self.buf[start..self.pos]).ok();
        self.pos += 1;
        match text.and_then(|t| t.parse::<i64>().ok()) {
            Some(n) => Ok(n),
            None => bail!("bencode: invalid integer"),
        }
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.int_until(b':')?;
        let remaining = self.buf.len() - self.pos;
        if len < 0 || len as u64 > remaining as u64 {
            bail!("bencode: invalid string length");
        }
        let s = &self.buf[self.pos..self.pos + len as usize];
        self.pos += len as usize;
        Ok(s)
    }

    fn value(&mut self, depth: usize) -> Result<Value<'a>> {
        self.nodes += 1;
        if depth > MAX_DEPTH || self.nodes > MAX_NODES {
            bail!("bencode: input too deeply nested or too large");
        }
        match self.peek()? {
            b'i' => {
                self.pos += 1;
                Ok(Value::Int(self.int_until(b'e')?))
            }
            b'l' => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    items.push(self.value(depth + 1)?);
                }
                self.pos += 1;
                Ok(Value::List(items))
            }
            b'd' => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    let key = self.bytes()?;
                    items.push((key, self.value(depth + 1)?));
                }
                self.pos += 1;
                Ok(Value::Dict(items))
            }
            b'0'..=b'9' => Ok(Value::Bytes(self.bytes()?)),
            _ => bail!("bencode: unexpected byte"),
        }
    }
}

/// Decodes one value from the start of `buf`, returning it and the bytes consumed.
pub fn decode_prefix(buf: &[u8]) -> Result<(Value<'_>, usize)> {
    let mut p = Parser {
        buf,
        pos: 0,
        nodes: 0,
    };
    let v = p.value(0)?;
    Ok((v, p.pos))
}

/// Decodes a value that must span the whole buffer.
pub fn decode(buf: &[u8]) -> Result<Value<'_>> {
    let (v, used) = decode_prefix(buf)?;
    if used != buf.len() {
        bail!("bencode: trailing data");
    }
    Ok(v)
}

/// Returns the raw encoded bytes of `key`'s value in a top-level dictionary.
/// Needed to hash the `info` dictionary exactly as it appears on the wire.
pub fn raw_dict_value<'a>(buf: &'a [u8], key: &[u8]) -> Result<Option<&'a [u8]>> {
    let mut p = Parser {
        buf,
        pos: 0,
        nodes: 0,
    };
    if p.peek()? != b'd' {
        bail!("bencode: expected a dictionary");
    }
    p.pos += 1;
    while p.peek()? != b'e' {
        let k = p.bytes()?;
        let start = p.pos;
        p.value(1)?;
        if k == key {
            return Ok(Some(&buf[start..p.pos]));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_types() {
        let v = decode(b"d1:ai-42e1:bl4:spami0ee1:cd1:x0:ee").unwrap();
        assert_eq!(v.int(b"a"), Some(-42));
        let l = v.get(b"b").unwrap().as_list().unwrap();
        assert_eq!(l[0].as_bytes(), Some(&b"spam"[..]));
        assert_eq!(l[1].as_int(), Some(0));
        assert_eq!(v.get(b"c").unwrap().bytes(b"x"), Some(&b""[..]));
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            &b"i12"[..],
            b"5:abc",
            b"l",
            b"d1:a",
            b"x",
            b"i1ei2e",
            b"-1:a",
            b"ie",
            b"",
        ] {
            assert!(decode(bad).is_err(), "{:?}", bad);
        }
        assert!(decode(b"99999999999999999999999:a").is_err());
    }

    #[test]
    fn rejects_deep_nesting() {
        let mut deep = vec![b'l'; 10_000];
        deep.extend(vec![b'e'; 10_000]);
        assert!(decode(&deep).is_err());
    }

    #[test]
    fn raw_value_span() {
        let buf = b"d1:ai1e4:infod1:xi2ee1:zi3ee";
        assert_eq!(
            raw_dict_value(buf, b"info").unwrap(),
            Some(&b"d1:xi2ee"[..])
        );
        assert_eq!(raw_dict_value(buf, b"nope").unwrap(), None);
    }

    #[test]
    fn prefix_reports_length() {
        let (v, n) = decode_prefix(b"d1:ai1eeTRAILING").unwrap();
        assert_eq!(v.int(b"a"), Some(1));
        assert_eq!(n, 8);
    }
}
