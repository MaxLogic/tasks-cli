//! Canonical Markdown framing and content digests.
use sha2::{Digest, Sha256};

pub fn sha256(source: &[u8]) -> String {
    crate::format_hash(&Sha256::digest(source))
}

#[cfg(feature = "server")]
pub(crate) fn write_canonical_frame(
    out: &mut impl std::io::Write,
    kind: &str,
    content: &str,
) -> Result<(), crate::AppError> {
    let digest = crate::markdown::sha256(content.as_bytes());
    writeln!(
        out,
        "<!-- tasks-cli:canonical-v1:{kind} bytes={} sha256={digest} -->",
        content.len()
    )?;
    out.write_all(content.as_bytes())?;
    if !content.ends_with('\n') {
        out.write_all(b"\n")?;
    }
    writeln!(
        out,
        "<!-- tasks-cli:canonical-v1:end-{kind} sha256={digest} -->"
    )?;
    Ok(())
}
