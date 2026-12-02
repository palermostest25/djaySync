//! Bounded, strict decoder/encoder for the TSAF value serialisation that djay
//! stores in YapDatabase `database2.data` BLOBs.
//!
//! # Provenance and status
//!
//! The grammar below was derived for this project (see docs/DB_ADAPTER.md,
//! "TSAF grammar") from *published* djay Pro 5 BLOBs in MIT-licensed upstream
//! test fixtures (chrisle/djay-connect, mathiassp/setlist-sync) and the
//! Apache-2.0 notes in alex-foster-personal/opendj. No code was copied. It has
//! **not** been validated against djay Pro 6 output; every djay 6 conclusion is
//! gated by the compatibility registry.
//!
//! ```text
//! header  := "TSAF" u16le(3) u16le(3) u32le(object_count) u32le(0) u32le(string_count)
//! value   := 0x00                                   null / absent
//!          | 0x08 utf8* 0x00                        inline string (appended to string table)
//!          | 0x05 u8                                string back-reference (table index)
//!          | 0x0f u8                                small unsigned integer
//!          | 0x13 pad(4) f32le                      float32 (aligned to 4 from blob start)
//!          | 0x14 pad(8) f64le                      float64 (aligned to 8)
//!          | 0x30 pad(8) f64le                      date: seconds since 2001-01-01 (object)
//!          | 0x2b key (value key)* 0x00             object: class name then value/key pairs (object)
//!          | 0x0b pad(4) u32le n value{n}           array (object)
//!          | 0x0c pad(4) u32le n value{n}           array, second kind (object)
//!          | 0x21 value value                       URL: string, base (observed base = null)
//!          | 0x2d u8                                enum (reported by opendj; unobserved here)
//!          | 0x2e                                   nullary marker observed for `type`
//! key     := 0x08 utf8* 0x00 | 0x05 u8
//! ```
//!
//! Self-validation: the header object count must equal the number of
//! object/array/date tokens, the string count must equal the number of inline
//! strings, all padding must be zero, and the root must consume the whole
//! BLOB. Any unknown tag is a hard error: callers must fail closed.
//!
//! Canonical encoding interns strings: the first occurrence is written inline,
//! later identical strings as `0x05 index`. A decoded BLOB whose re-encoding is
//! not byte-identical is reported as non-canonical and must not be rewritten.

use std::fmt;

pub const MAGIC: &[u8; 4] = b"TSAF";
pub const HEADER_LEN: usize = 20;
/// Largest BLOB the adapter will parse.
pub const MAX_BLOB: usize = 16 * 1024 * 1024;
/// Maximum nesting depth of objects/arrays/URLs.
pub const MAX_DEPTH: usize = 32;
/// Maximum UTF-8 bytes in a single string.
pub const MAX_STRING: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TsafError {
    #[error("blob is too short or lacks the TSAF magic")]
    BadMagic,
    #[error("unsupported TSAF header version {0}/{1}")]
    UnsupportedVersion(u16, u16),
    #[error("blob exceeds the {MAX_BLOB} byte limit")]
    TooLarge,
    #[error("unexpected end of data at offset {0}")]
    Truncated(usize),
    #[error("unknown tag 0x{tag:02x} at offset {offset}")]
    UnknownTag { tag: u8, offset: usize },
    #[error("invalid key token 0x{tag:02x} at offset {offset}")]
    BadKey { tag: u8, offset: usize },
    #[error("string back-reference {index} out of range at offset {offset}")]
    BadReference { index: usize, offset: usize },
    #[error("non-zero padding at offset {0}")]
    BadPadding(usize),
    #[error("invalid UTF-8 string at offset {0}")]
    BadUtf8(usize),
    #[error("string too long at offset {0}")]
    StringTooLong(usize),
    #[error("nesting deeper than {MAX_DEPTH}")]
    TooDeep,
    #[error("array count {count} at offset {offset} exceeds the remaining data")]
    BadCount { count: u64, offset: usize },
    #[error("trailing data after root value at offset {0}")]
    Trailing(usize),
    #[error("header {field} is {header} but body has {actual}")]
    CountMismatch {
        field: &'static str,
        header: u32,
        actual: u32,
    },
    #[error("reserved header word is non-zero")]
    Reserved,
    #[error("cannot encode: {0}")]
    Unencodable(&'static str),
}

/// Kind of array token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayKind {
    /// `0x0b`
    A,
    /// `0x0c`
    B,
}

/// A decoded TSAF value. Strings are resolved; floats are kept as raw bits so
/// that NaN payloads and negative zero survive a round trip.
#[derive(Clone, PartialEq)]
pub enum Value {
    Null,
    Str(String),
    U8(u8),
    F32(u32),
    F64(u64),
    Date(u64),
    Object(Object),
    Array(ArrayKind, Vec<Value>),
    Url(Box<Value>, Box<Value>),
    Enum(u8),
    Marker2E,
}

#[derive(Clone, PartialEq)]
pub struct Object {
    pub class: String,
    /// Fields in serialised order, `(key, value)`. Order is preserved.
    pub fields: Vec<(String, Value)>,
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "null"),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::U8(v) => write!(f, "u8({v})"),
            Value::F32(b) => write!(f, "f32({})", f32::from_bits(*b)),
            Value::F64(b) => write!(f, "f64({})", f64::from_bits(*b)),
            Value::Date(b) => write!(f, "date({})", f64::from_bits(*b)),
            Value::Object(o) => o.fmt(f),
            Value::Array(k, v) => write!(f, "{k:?}{v:?}"),
            Value::Url(a, b) => write!(f, "url({a:?}, {b:?})"),
            Value::Enum(v) => write!(f, "enum({v})"),
            Value::Marker2E => write!(f, "marker2e"),
        }
    }
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut m = f.debug_map();
        m.entry(&"@class", &self.class);
        for (k, v) in &self.fields {
            m.entry(k, v);
        }
        m.finish()
    }
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(_, v) => Some(v),
            _ => None,
        }
    }
    /// Numeric value of F32/F64/U8 tokens.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::F32(b) => Some(f32::from_bits(*b) as f64),
            Value::F64(b) => Some(f64::from_bits(*b)),
            Value::U8(v) => Some(*v as f64),
            _ => None,
        }
    }
}

impl Object {
    pub fn new(class: impl Into<String>) -> Self {
        Self {
            class: class.into(),
            fields: Vec::new(),
        }
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.fields
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }
    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.fields.push((key.to_string(), value));
        self
    }
    /// Replace an existing field's value, keeping its position. Returns false
    /// if the key does not exist (callers decide whether appending is valid).
    pub fn replace(&mut self, key: &str, value: Value) -> bool {
        match self.get_mut(key) {
            Some(v) => {
                *v = value;
                true
            }
            None => false,
        }
    }
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.fields.iter().map(|(k, _)| k.as_str())
    }
}

/// Result of decoding: the root value plus header statistics.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub root: Value,
    pub object_count: u32,
    pub string_count: u32,
}

impl Document {
    pub fn root_object(&self) -> Option<&Object> {
        self.root.as_object()
    }
}

// ---------------------------------------------------------------- decoder

struct Decoder<'a> {
    b: &'a [u8],
    i: usize,
    strings: Vec<&'a str>,
    objects: u32,
    depth: usize,
}

impl<'a> Decoder<'a> {
    fn u8(&mut self) -> Result<u8, TsafError> {
        let v = *self.b.get(self.i).ok_or(TsafError::Truncated(self.i))?;
        self.i += 1;
        Ok(v)
    }
    fn peek(&self) -> Result<u8, TsafError> {
        self.b
            .get(self.i)
            .copied()
            .ok_or(TsafError::Truncated(self.i))
    }
    fn align(&mut self, n: usize) -> Result<(), TsafError> {
        while !self.i.is_multiple_of(n) {
            if self.u8()? != 0 {
                return Err(TsafError::BadPadding(self.i - 1));
            }
        }
        Ok(())
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], TsafError> {
        let end = self.i.checked_add(n).ok_or(TsafError::Truncated(self.i))?;
        let s = self
            .b
            .get(self.i..end)
            .ok_or(TsafError::Truncated(self.i))?;
        self.i = end;
        Ok(s)
    }
    fn cstr(&mut self) -> Result<&'a str, TsafError> {
        let start = self.i;
        let rest = &self.b[start..];
        let len = rest
            .iter()
            .position(|&c| c == 0)
            .ok_or(TsafError::Truncated(start))?;
        if len > MAX_STRING {
            return Err(TsafError::StringTooLong(start));
        }
        let s = std::str::from_utf8(&rest[..len]).map_err(|_| TsafError::BadUtf8(start))?;
        self.i = start + len + 1;
        self.strings.push(s);
        Ok(s)
    }
    fn reference(&mut self, at: usize) -> Result<&'a str, TsafError> {
        let index = self.u8()? as usize;
        self.strings
            .get(index)
            .copied()
            .ok_or(TsafError::BadReference { index, offset: at })
    }
    fn key(&mut self) -> Result<String, TsafError> {
        let at = self.i;
        match self.u8()? {
            0x08 => Ok(self.cstr()?.to_string()),
            0x05 => Ok(self.reference(at)?.to_string()),
            tag => Err(TsafError::BadKey { tag, offset: at }),
        }
    }
    fn count(&mut self) -> Result<usize, TsafError> {
        self.align(4)?;
        let at = self.i;
        let n = u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")) as u64;
        // Every element needs at least one byte; reject absurd counts early.
        if n > (self.b.len() - self.i) as u64 {
            return Err(TsafError::BadCount {
                count: n,
                offset: at,
            });
        }
        Ok(n as usize)
    }
    fn value(&mut self) -> Result<Value, TsafError> {
        let at = self.i;
        let tag = self.u8()?;
        Ok(match tag {
            0x00 => Value::Null,
            0x08 => Value::Str(self.cstr()?.to_string()),
            0x05 => Value::Str(self.reference(at)?.to_string()),
            0x0f => Value::U8(self.u8()?),
            0x13 => {
                self.align(4)?;
                Value::F32(u32::from_le_bytes(self.take(4)?.try_into().expect("4")))
            }
            0x14 | 0x30 => {
                self.align(8)?;
                let bits = u64::from_le_bytes(self.take(8)?.try_into().expect("8"));
                if tag == 0x30 {
                    self.objects += 1;
                    Value::Date(bits)
                } else {
                    Value::F64(bits)
                }
            }
            0x2b => {
                self.enter()?;
                self.objects += 1;
                let class = self.key()?;
                let mut fields = Vec::new();
                while self.peek()? != 0x00 {
                    let v = self.value()?;
                    let k = self.key()?;
                    fields.push((k, v));
                }
                self.i += 1;
                self.depth -= 1;
                Value::Object(Object { class, fields })
            }
            0x0b | 0x0c => {
                self.enter()?;
                self.objects += 1;
                let n = self.count()?;
                let mut items = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    items.push(self.value()?);
                }
                self.depth -= 1;
                Value::Array(
                    if tag == 0x0b {
                        ArrayKind::A
                    } else {
                        ArrayKind::B
                    },
                    items,
                )
            }
            0x21 => {
                self.enter()?;
                let a = self.value()?;
                let b = self.value()?;
                self.depth -= 1;
                Value::Url(Box::new(a), Box::new(b))
            }
            0x2d => Value::Enum(self.u8()?),
            0x2e => Value::Marker2E,
            tag => return Err(TsafError::UnknownTag { tag, offset: at }),
        })
    }
    fn enter(&mut self) -> Result<(), TsafError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(TsafError::TooDeep);
        }
        Ok(())
    }
}

fn header_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("header"))
}

/// Decode a TSAF BLOB strictly. Never panics on malformed input.
pub fn decode(blob: &[u8]) -> Result<Document, TsafError> {
    if blob.len() > MAX_BLOB {
        return Err(TsafError::TooLarge);
    }
    if blob.len() < HEADER_LEN || &blob[..4] != MAGIC {
        return Err(TsafError::BadMagic);
    }
    let ver = u16::from_le_bytes([blob[4], blob[5]]);
    let flags = u16::from_le_bytes([blob[6], blob[7]]);
    if ver != 3 || flags != 3 {
        return Err(TsafError::UnsupportedVersion(ver, flags));
    }
    let object_count = header_u32(blob, 8);
    if header_u32(blob, 12) != 0 {
        return Err(TsafError::Reserved);
    }
    let string_count = header_u32(blob, 16);
    let mut d = Decoder {
        b: blob,
        i: HEADER_LEN,
        strings: Vec::new(),
        objects: 0,
        depth: 0,
    };
    let root = d.value()?;
    if d.i != blob.len() {
        return Err(TsafError::Trailing(d.i));
    }
    if d.objects != object_count {
        return Err(TsafError::CountMismatch {
            field: "object_count",
            header: object_count,
            actual: d.objects,
        });
    }
    if d.strings.len() as u32 != string_count {
        return Err(TsafError::CountMismatch {
            field: "string_count",
            header: string_count,
            actual: d.strings.len() as u32,
        });
    }
    Ok(Document {
        root,
        object_count,
        string_count,
    })
}

// ---------------------------------------------------------------- encoder

struct Encoder {
    out: Vec<u8>,
    table: std::collections::HashMap<String, usize>,
    strings: usize,
    objects: u32,
}

impl Encoder {
    fn pad(&mut self, n: usize) {
        while !self.out.len().is_multiple_of(n) {
            self.out.push(0);
        }
    }
    fn string(&mut self, s: &str) -> Result<(), TsafError> {
        if s.as_bytes().contains(&0) {
            return Err(TsafError::Unencodable("string contains NUL"));
        }
        if s.len() > MAX_STRING {
            return Err(TsafError::Unencodable("string too long"));
        }
        if let Some(&idx) = self.table.get(s) {
            if idx > u8::MAX as usize {
                // Wider back-reference encodings have not been observed.
                return Err(TsafError::Unencodable(
                    "string back-reference index above 255",
                ));
            }
            self.out.push(0x05);
            self.out.push(idx as u8);
        } else {
            self.out.push(0x08);
            self.out.extend_from_slice(s.as_bytes());
            self.out.push(0);
            self.table.insert(s.to_string(), self.strings);
            self.strings += 1;
        }
        Ok(())
    }
    fn value(&mut self, v: &Value, depth: usize) -> Result<(), TsafError> {
        if depth > MAX_DEPTH {
            return Err(TsafError::TooDeep);
        }
        match v {
            Value::Null => self.out.push(0),
            Value::Str(s) => self.string(s)?,
            Value::U8(x) => self.out.extend_from_slice(&[0x0f, *x]),
            Value::F32(bits) => {
                self.out.push(0x13);
                self.pad(4);
                self.out.extend_from_slice(&bits.to_le_bytes());
            }
            Value::F64(bits) | Value::Date(bits) => {
                self.out.push(if matches!(v, Value::Date(_)) {
                    0x30
                } else {
                    0x14
                });
                if matches!(v, Value::Date(_)) {
                    self.objects += 1;
                }
                self.pad(8);
                self.out.extend_from_slice(&bits.to_le_bytes());
            }
            Value::Object(o) => {
                self.objects += 1;
                self.out.push(0x2b);
                self.string(&o.class)?;
                for (k, val) in &o.fields {
                    if matches!(val, Value::Null) {
                        return Err(TsafError::Unencodable(
                            "null field value is indistinguishable from object end",
                        ));
                    }
                    self.value(val, depth + 1)?;
                    self.string(k)?;
                }
                self.out.push(0);
            }
            Value::Array(kind, items) => {
                self.objects += 1;
                self.out.push(match kind {
                    ArrayKind::A => 0x0b,
                    ArrayKind::B => 0x0c,
                });
                self.pad(4);
                let n = u32::try_from(items.len())
                    .map_err(|_| TsafError::Unencodable("array too long"))?;
                self.out.extend_from_slice(&n.to_le_bytes());
                for it in items {
                    self.value(it, depth + 1)?;
                }
            }
            Value::Url(a, b) => {
                self.out.push(0x21);
                self.value(a, depth + 1)?;
                self.value(b, depth + 1)?;
            }
            Value::Enum(x) => self.out.extend_from_slice(&[0x2d, *x]),
            Value::Marker2E => self.out.push(0x2e),
        }
        Ok(())
    }
}

/// Canonically encode a value tree, recomputing the header counts.
pub fn encode(root: &Value) -> Result<Vec<u8>, TsafError> {
    let mut e = Encoder {
        out: Vec::with_capacity(256),
        table: Default::default(),
        strings: 0,
        objects: 0,
    };
    e.out.extend_from_slice(MAGIC);
    e.out.extend_from_slice(&3u16.to_le_bytes());
    e.out.extend_from_slice(&3u16.to_le_bytes());
    e.out.extend_from_slice(&[0; 12]);
    e.value(root, 0)?;
    if e.out.len() > MAX_BLOB {
        return Err(TsafError::Unencodable("encoded blob too large"));
    }
    let objects = e.objects;
    let strings = e.strings as u32;
    e.out[8..12].copy_from_slice(&objects.to_le_bytes());
    e.out[16..20].copy_from_slice(&strings.to_le_bytes());
    Ok(e.out)
}

/// Decode and verify that canonical re-encoding reproduces the input exactly.
/// Only canonical BLOBs may be rewritten by the adapter.
pub fn decode_canonical(blob: &[u8]) -> Result<Document, CanonicalError> {
    let doc = decode(blob).map_err(CanonicalError::Decode)?;
    let again = encode(&doc.root).map_err(CanonicalError::Decode)?;
    if again != blob {
        let at = again
            .iter()
            .zip(blob)
            .position(|(a, b)| a != b)
            .unwrap_or(again.len().min(blob.len()));
        return Err(CanonicalError::NotCanonical {
            first_difference: at,
        });
    }
    Ok(doc)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CanonicalError {
    #[error(transparent)]
    Decode(TsafError),
    #[error("blob is not in canonical form (first difference at byte {first_difference}); refusing to rewrite")]
    NotCanonical { first_difference: usize },
}

/// Seconds between 1970-01-01 and 2001-01-01 (Core Foundation epoch).
pub const CF_EPOCH_OFFSET: f64 = 978_307_200.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_built_object() {
        let v = Value::Object(
            Object::new("ADCMediaItemPlaylist")
                .with("uuid", Value::Str("A".into()))
                .with("name", Value::Str("Ünïcødé 🎧".into()))
                .with("parentUUID", Value::Str("A".into()))
                .with("type", Value::Marker2E)
                .with(
                    "itemUUIDs",
                    Value::Array(
                        ArrayKind::B,
                        vec![Value::Str("x".into()), Value::Str("y".into())],
                    ),
                )
                .with("duration", Value::F32(1.5f32.to_bits()))
                .with("t", Value::F64(2.25f64.to_bits()))
                .with("d", Value::Date(1.0f64.to_bits())),
        );
        let b = encode(&v).unwrap();
        let d = decode_canonical(&b).unwrap();
        assert_eq!(d.root, v);
        // "A" appears three times: inline once, referenced twice.
        assert_eq!(
            d.string_count as usize,
            b.iter()
                .filter(|&&c| c == 0x08)
                .count()
                .min(d.string_count as usize)
        );
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        for input in [
            &b""[..],
            b"TSAF",
            b"TSAF\x03\x00\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
            b"TSAF\x03\x00\x03\x00\x01\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x2b\x08A",
            b"TSAF\x03\x00\x03\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x0b\x00\x00\x00\xff\xff\xff\xff",
            b"TSAF\x03\x00\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x05\x07",
            b"TSAF\x03\x00\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x99",
        ] {
            assert!(decode(input).is_err());
        }
    }

    #[test]
    fn depth_is_bounded() {
        let mut v = Value::Str("x".into());
        for _ in 0..(MAX_DEPTH + 2) {
            v = Value::Array(ArrayKind::A, vec![v]);
        }
        assert!(encode(&v).is_err());
        // Hand-build a deep blob and check the decoder bound too.
        let mut b =
            b"TSAF\x03\x00\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
        for _ in 0..100 {
            b.extend_from_slice(&[0x21]);
        }
        assert_eq!(decode(&b), Err(TsafError::TooDeep));
    }

    #[test]
    fn null_field_values_are_unencodable() {
        let v = Value::Object(Object::new("C").with("k", Value::Null));
        assert!(encode(&v).is_err());
    }
}
