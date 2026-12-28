#![deny(unsafe_code)] // Owner-approved Win32 clipboard FFI is isolated in one module.
#![deny(clippy::print_stdout)] // `print!` panics on a closed stdout; use `output::write_stdout`.

pub mod attachment;
pub mod attribution;
pub mod backup;
pub mod bulk;
pub mod cli;
pub mod error;
pub mod fingerprint;
pub mod history;
pub mod interop;
pub mod keys;
pub mod markdown;
pub mod model;
pub mod output;
pub mod private_fs;
pub mod problems;
pub mod registry;
#[cfg(feature = "remote")]
pub mod remote;
#[cfg(feature = "server")]
pub mod server;
pub mod storage;
pub mod store;
pub mod telemetry;

pub use error::AppError;

/// Encode a binary digest as two lowercase hex digits per byte.
fn format_hash(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(HEX[usize::from(byte >> 4)] as char);
        text.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    text
}

#[test]
fn digest_hex_keeps_leading_zeroes_and_lowercase() {
    assert_eq!(format_hash(&[0x00, 0x01, 0x0a, 0xab, 0xff]), "00010aabff");
}

pub mod full_text;
pub mod labels;

pub mod clipboard;
pub mod enrich;
pub mod viewer;
