use std::fmt::Write;
use std::io::{Cursor, ErrorKind, Read};
use std::path::{Path, PathBuf};

use color_eyre::eyre::{Context, Result, bail, ensure, eyre};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use kraai_execution_types::image::{
    ImageAttachment, ImageBounds, MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS,
};
use kraai_io::fs::{FinalSymlinkPolicy, open_regular_file};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

const JPEG_QUALITY: u8 = 90;
const IMAGE_DECODER_LIMIT: u32 = 2;
static IMAGE_DECODERS: Semaphore = Semaphore::const_new(IMAGE_DECODER_LIMIT as usize);

#[derive(Debug, Clone)]
pub struct FileImageStore {
    root: PathBuf,
    directory: PathBuf,
}

impl FileImageStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.to_path_buf(),
            directory: data_dir.join("images"),
        }
    }

    pub async fn import(&self, bytes: Vec<u8>) -> Result<ImageAttachment> {
        ensure!(
            bytes.len() <= MAX_IMAGE_BYTES,
            "Image exceeds {MAX_IMAGE_BYTES} bytes"
        );
        let permit = IMAGE_DECODERS.acquire().await?;
        let (attachment, bytes) = tokio::task::spawn_blocking(move || {
            let bytes = convert_to_sendable(bytes)?;
            let attachment = inspect(&bytes)?;
            drop(permit);
            Ok::<_, color_eyre::Report>((attachment, bytes))
        })
        .await
        .context("Image validation task failed")??;
        kraai_io::fs::atomic_replace_in_async(
            &self.root,
            &self.directory.join(&attachment.id),
            &bytes,
        )
        .await?
        .into_result()?;
        Ok(attachment)
    }

    pub async fn read(&self, attachment: &ImageAttachment) -> Result<Vec<u8>> {
        attachment.validate().map_err(|error| eyre!(error))?;
        let permit = IMAGE_DECODERS.acquire().await?;
        let path = self.directory.join(&attachment.id);
        let attachment = attachment.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            read_verified(&path, &attachment)
        })
        .await
        .context("Stored image validation task failed")?
    }

    /// Reads the image, or a copy shrunk to fit `bounds`. The copy keeps the original's format and
    /// is stored next to it, so every request sends the same bytes.
    pub async fn read_within(
        &self,
        attachment: &ImageAttachment,
        bounds: ImageBounds,
    ) -> Result<Vec<u8>> {
        if bounds.allow(attachment) {
            return self.read(attachment).await;
        }
        attachment.validate().map_err(|error| eyre!(error))?;
        let path = self.directory.join(format!(
            "{}-{}-{}",
            attachment.id, bounds.side, bounds.bytes
        ));
        let stored = path.clone();
        if let Some(bytes) = tokio::task::spawn_blocking(move || read_shrunk(&stored)).await?? {
            return Ok(bytes);
        }
        let original = self.read(attachment).await?;
        let permit = IMAGE_DECODERS.acquire().await?;
        let bytes = tokio::task::spawn_blocking(move || {
            let shrunk = shrink(&original, bounds);
            drop(permit);
            shrunk
        })
        .await
        .context("Image resize task failed")??;
        kraai_io::fs::atomic_replace_in_async(&self.root, &path, &bytes)
            .await?
            .into_result()?;
        Ok(bytes)
    }
}

fn read_shrunk(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut file = match open_regular_file(path, FinalSymlinkPolicy::Reject) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Failed to read resized image"),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn convert_to_sendable(bytes: Vec<u8>) -> Result<Vec<u8>> {
    if image::guess_format(&bytes).ok() != Some(ImageFormat::WebP) {
        return Ok(bytes);
    }
    shrink(
        &bytes,
        ImageBounds {
            side: u32::MAX,
            bytes: MAX_IMAGE_BYTES as u64,
        },
    )
}

fn shrink(bytes: &[u8], bounds: ImageBounds) -> Result<Vec<u8>> {
    let (mime_type, mut decoder) = open_decoder(bytes)?;
    let orientation = decoder.orientation()?;
    let mut original = DynamicImage::from_decoder(decoder).context("Invalid image data")?;
    original.apply_orientation(orientation);
    let mut side = original.width().max(original.height()).min(bounds.side);
    loop {
        let resized = original.resize(side, side, FilterType::Lanczos3);
        let mut encoded = Cursor::new(Vec::new());
        if mime_type == "image/jpeg" {
            resized
                .write_with_encoder(JpegEncoder::new_with_quality(&mut encoded, JPEG_QUALITY))?;
        } else {
            resized.write_to(&mut encoded, ImageFormat::Png)?;
        }
        let encoded = encoded.into_inner();
        if encoded.len() as u64 <= bounds.bytes {
            return Ok(encoded);
        }
        ensure!(side > 1, "Image cannot be made small enough to send");
        side = (side / 5 * 4).max(1);
    }
}

fn read_verified(path: &Path, attachment: &ImageAttachment) -> Result<Vec<u8>> {
    let file = open_regular_file(path, FinalSymlinkPolicy::Reject)
        .with_context(|| format!("Failed to read image {}", attachment.id))?;
    ensure!(
        file.metadata()?.len() == attachment.byte_length,
        "Stored image length does not match attachment"
    );
    let mut bytes = Vec::with_capacity(usize::try_from(attachment.byte_length)?);
    file.take(attachment.byte_length + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == attachment.byte_length && digest(&bytes)? == attachment.id,
        "Stored image does not match attachment"
    );
    let (mime_type, decoder) = open_decoder(&bytes)?;
    ensure!(
        mime_type == attachment.mime_type
            && decoder.dimensions() == (attachment.width, attachment.height),
        "Stored image does not match attachment"
    );
    drop(decoder);
    Ok(bytes)
}

fn open_decoder(bytes: &[u8]) -> Result<(&'static str, impl ImageDecoder + '_)> {
    let format = image::guess_format(bytes).context("Invalid image")?;
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every image format other than PNG, JPEG and WebP is rejected"
    )]
    let mime_type = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::WebP => "image/webp",
        _ => bail!("Only PNG, JPEG and WebP images are supported"),
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_PIXELS as u32);
    limits.max_image_height = Some(MAX_IMAGE_PIXELS as u32);
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 8);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let decoder = reader.into_decoder().context("Invalid image header")?;
    let (width, height) = decoder.dimensions();
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS,
        "Image must contain 1 to {MAX_IMAGE_PIXELS} pixels"
    );
    ensure!(
        decoder.total_bytes() <= MAX_IMAGE_PIXELS * 8,
        "Decoded image exceeds memory limit"
    );
    Ok((mime_type, decoder))
}

fn digest(bytes: &[u8]) -> Result<String> {
    let mut id = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(id, "{byte:02x}")?;
    }
    Ok(id)
}

fn inspect(bytes: &[u8]) -> Result<ImageAttachment> {
    ensure!(
        bytes.len() <= MAX_IMAGE_BYTES,
        "Image exceeds {MAX_IMAGE_BYTES} bytes"
    );
    let (mime_type, decoder) = open_decoder(bytes)?;
    let (width, height) = decoder.dimensions();
    let decoded_length = usize::try_from(decoder.total_bytes())?;
    let mut decoded = vec![0; decoded_length];
    decoder
        .read_image(&mut decoded)
        .context("Invalid image data")?;
    Ok(ImageAttachment {
        id: digest(bytes)?,
        mime_type: mime_type.to_string(),
        width,
        height,
        byte_length: bytes.len() as u64,
    })
}

#[cfg(test)]
mod tests;
