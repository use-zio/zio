//! Compile-time materialization of embedded `ZBW1` binary stdlib artifacts.
//!
//! `assets/std/{core,hof}.zbw1.b64` are stored as pure-ASCII wrapped Base64 in
//! git so text-based patch/review/MCP pipelines carry them losslessly. At build
//! time this script decodes them into `$OUT_DIR/{core,hof}.zbw1`, allowing
//! `zio-core` to `include_bytes!` zero-copy `ZBW1` payloads with zero runtime
//! Base64 or `serde_json` overhead.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    for name in ["core", "hof"] {
        let src = manifest_dir
            .join("assets/std")
            .join(format!("{name}.zbw1.b64"));
        println!("cargo:rerun-if-changed={}", src.display());
        let encoded = fs::read_to_string(&src)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", src.display()));
        let decoded = decode_base64(&encoded)
            .unwrap_or_else(|e| panic!("failed to decode {}: {e}", src.display()));
        assert!(
            decoded.starts_with(b"ZBW1"),
            "{} did not decode to a ZBW1 payload",
            src.display()
        );
        let dst = out_dir.join(format!("{name}.zbw1"));
        fs::write(&dst, &decoded)
            .unwrap_or_else(|e| panic!("failed to write {}: {e}", dst.display()));
    }

    // Optional precompiled self-hosted compiler artifact (Cut 51).
    // When `assets/compiler/compiler.zbw1.b64` is present, decode it into
    // `$OUT_DIR/compiler.zbw1` and enable `cfg(has_compiler_zbw1)` so cold
    // starts install the compiled bytecode frontend directly (~30 ms) instead
    // of AST-interpreting 345 KB of compiler source on every process launch.
    println!("cargo:rustc-check-cfg=cfg(has_compiler_zbw2)");
    println!("cargo:rustc-check-cfg=cfg(has_compiler_zbw1)");
    let compiler_dir = manifest_dir.join("assets/compiler");
    let compiler_zbw2_src = compiler_dir.join("compiler.zbw2.b64");
    let compiler_src = compiler_dir.join("compiler.zbw1.b64");
    if compiler_zbw2_src.exists() {
        println!("cargo:rerun-if-changed={}", compiler_zbw2_src.display());
        let encoded = fs::read_to_string(&compiler_zbw2_src)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", compiler_zbw2_src.display()));
        let decoded = decode_base64(&encoded)
            .unwrap_or_else(|e| panic!("failed to decode {}: {e}", compiler_zbw2_src.display()));
        assert!(
            decoded.starts_with(b"ZBW2"),
            "{} did not decode to a ZBW2 payload",
            compiler_zbw2_src.display()
        );
        let dst = out_dir.join("compiler.zbw2");
        fs::write(&dst, &decoded)
            .unwrap_or_else(|e| panic!("failed to write {}: {e}", dst.display()));
        println!("cargo:rustc-cfg=has_compiler_zbw2");
    } else if compiler_src.exists() {
        println!("cargo:rerun-if-changed={}", compiler_src.display());
        let encoded = fs::read_to_string(&compiler_src)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", compiler_src.display()));
        let decoded = decode_base64(&encoded)
            .unwrap_or_else(|e| panic!("failed to decode {}: {e}", compiler_src.display()));
        assert!(
            decoded.starts_with(b"ZBW1"),
            "{} did not decode to a ZBW1 payload",
            compiler_src.display()
        );
        let dst = out_dir.join("compiler.zbw1");
        fs::write(&dst, &decoded)
            .unwrap_or_else(|e| panic!("failed to write {}: {e}", dst.display()));
        println!("cargo:rustc-cfg=has_compiler_zbw1");
    } else {
        println!("cargo:rerun-if-changed={}", compiler_dir.display());
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = [0u8; 4];
    let mut len = 0usize;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        buf[len] = b;
        len += 1;
        if len == 4 {
            decode_quad(buf, &mut out)?;
            len = 0;
        }
    }
    if len != 0 {
        return Err(format!("trailing non-4-byte base64 group ({len} bytes)"));
    }
    Ok(out)
}

fn decode_quad(quad: [u8; 4], out: &mut Vec<u8>) -> Result<(), String> {
    let v0 = decode_val(quad[0])?;
    let v1 = decode_val(quad[1])?;
    let p2 = quad[2] == b'=';
    let p3 = quad[3] == b'=';
    out.push((v0 << 2) | (v1 >> 4));
    if !p2 {
        let v2 = decode_val(quad[2])?;
        out.push((v1 << 4) | (v2 >> 2));
        if !p3 {
            let v3 = decode_val(quad[3])?;
            out.push((v2 << 6) | v3);
        }
    } else if !p3 {
        return Err("invalid base64 padding".to_string());
    }
    Ok(())
}

fn decode_val(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("invalid base64 byte: 0x{b:02x}")),
    }
}
