use std::io::Read;

use color_eyre::eyre::ensure;
use flate2::read::MultiGzDecoder;

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

pub(super) fn decode(body: Vec<u8>, limit: usize) -> color_eyre::Result<Vec<u8>> {
    if !body.starts_with(&GZIP_MAGIC) {
        return Ok(body);
    }
    let mut decoded = Vec::new();
    MultiGzDecoder::new(body.as_slice())
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut decoded)?;
    ensure!(decoded.len() <= limit, "Model catalog exceeds size limit");
    Ok(decoded)
}

#[cfg(test)]
mod tests;
