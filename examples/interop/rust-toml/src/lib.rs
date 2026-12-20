//! Reference Rust `cdylib` for Zio Tier-1 CFFI (`examples/interop/rust-toml`).
//!
//! Demonstrates the four Zio FFI red lines:
//! 1. Zero host authority inside the library (pure buffer-in -> buffer-out).
//! 2. Coarse-grained UTF-8 Buffer crossing (TOML text in -> JSON UTF-8 out).
//! 3. No callbacks or continuation escape across the C ABI boundary.
//! 4. Explicit deterministic ownership (`zio_toml_free_buf` called once).
//!
//! This reference ships with zero external crate dependencies so it builds
//! offline in any environment; in production, swap `parse_toml_subset` for
//! `toml::from_str::<toml::Value>` + `serde_json::to_vec`.

use std::collections::BTreeMap;
use std::slice;

pub const ZIO_TOML_OK: i32 = 0;
pub const ZIO_TOML_ERR_NULL: i32 = 1;
pub const ZIO_TOML_ERR_UTF8: i32 = 2;
pub const ZIO_TOML_ERR_SYNTAX: i32 = 3;

#[derive(Debug, Clone, PartialEq)]
enum TomlVal {
    Str(String),
    Int(i64),
    Bool(bool),
    Table(BTreeMap<String, TomlVal>),
}

fn json_escape(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_json(val: &TomlVal, out: &mut String) {
    match val {
        TomlVal::Str(s) => json_escape(s, out),
        TomlVal::Int(n) => out.push_str(&n.to_string()),
        TomlVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        TomlVal::Table(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_escape(k, out);
                out.push(':');
                write_json(v, out);
            }
            out.push('}');
        }
    }
}

fn parse_scalar(raw: &str) -> Result<TomlVal, i32> {
    let s = raw.trim();
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        return Ok(TomlVal::Str(s[1..s.len() - 1].to_string()));
    }
    if s == "true" {
        return Ok(TomlVal::Bool(true));
    }
    if s == "false" {
        return Ok(TomlVal::Bool(false));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Ok(TomlVal::Int(n));
    }
    Err(ZIO_TOML_ERR_SYNTAX)
}

fn parse_toml_subset(input: &str) -> Result<String, i32> {
    let mut root: BTreeMap<String, TomlVal> = BTreeMap::new();
    let mut current_section: Option<String> = None;

    for raw_line in input.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            if section.is_empty() {
                return Err(ZIO_TOML_ERR_SYNTAX);
            }
            root.entry(section.to_string())
                .or_insert_with(|| TomlVal::Table(BTreeMap::new()));
            current_section = Some(section.to_string());
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(ZIO_TOML_ERR_SYNTAX);
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(ZIO_TOML_ERR_SYNTAX);
        }
        let val = parse_scalar(v)?;
        if let Some(sec) = &current_section {
            if let Some(TomlVal::Table(tbl)) = root.get_mut(sec) {
                tbl.insert(key.to_string(), val);
            }
        } else {
            root.insert(key.to_string(), val);
        }
    }

    let mut json = String::new();
    write_json(&TomlVal::Table(root), &mut json);
    Ok(json)
}

/// Parses a UTF-8 TOML buffer into a newly allocated UTF-8 JSON buffer.
/// On success (`0`), caller owns `*out_ptr` of length `*out_len` and MUST
/// release it exactly once with `zio_toml_free_buf`.
#[no_mangle]
pub unsafe extern "C" fn zio_toml_parse_to_json(
    input_ptr: *const u8,
    input_len: usize,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() || (input_ptr.is_null() && input_len > 0) {
        return ZIO_TOML_ERR_NULL;
    }
    let bytes = if input_len == 0 {
        &[]
    } else {
        slice::from_raw_parts(input_ptr, input_len)
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return ZIO_TOML_ERR_UTF8;
    };
    match parse_toml_subset(text) {
        Ok(json) => {
            let mut buf = json.into_bytes().into_boxed_slice();
            let len = buf.len();
            let ptr = buf.as_mut_ptr();
            std::mem::forget(buf);
            *out_ptr = ptr;
            *out_len = len;
            ZIO_TOML_OK
        }
        Err(code) => code,
    }
}

/// Releases a buffer returned by `zio_toml_parse_to_json` exactly once.
#[no_mangle]
pub unsafe extern "C" fn zio_toml_free_buf(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, len);
        drop(Box::from_raw(slice_ptr));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_round_trip_and_deterministic_free() {
        let toml = b"name = \"zio\"\nedition = 1\n[release]\nready = true\n";
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = unsafe {
            zio_toml_parse_to_json(toml.as_ptr(), toml.len(), &mut out_ptr, &mut out_len)
        };
        assert_eq!(rc, ZIO_TOML_OK);
        assert!(!out_ptr.is_null());
        let json = unsafe {
            let bytes = slice::from_raw_parts(out_ptr, out_len);
            std::str::from_utf8(bytes).expect("valid utf8").to_string()
        };
        unsafe { zio_toml_free_buf(out_ptr, out_len) };
        assert_eq!(
            json,
            r#"{"edition":1,"name":"zio","release":{"ready":true}}"#
        );
    }

    #[test]
    fn c_abi_rejects_invalid_syntax_with_typed_error_code() {
        let bad = b"not a valid toml line\n";
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = unsafe {
            zio_toml_parse_to_json(bad.as_ptr(), bad.len(), &mut out_ptr, &mut out_len)
        };
        assert_eq!(rc, ZIO_TOML_ERR_SYNTAX);
        assert!(out_ptr.is_null());
    }
}
