use super::*;

fn fixture(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn reads_wait_for_a_decoder_without_occupying_a_blocking_worker() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    let bytes = fixture(ImageFormat::Png);
    let attachment = inspect(&bytes).unwrap();
    std::fs::create_dir(&store.directory).unwrap();
    std::fs::write(store.directory.join(&attachment.id), bytes).unwrap();

    let (started, workers) = std::sync::mpsc::channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .on_thread_start(move || started.send(()).unwrap())
        .build()
        .unwrap();
    runtime.block_on(async {
        let _permits = IMAGE_DECODERS
            .acquire_many(IMAGE_DECODER_LIMIT)
            .await
            .unwrap();
        let mut read = std::pin::pin!(store.read(&attachment));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(read.as_mut().poll(&mut context).is_pending());
    });
    drop(runtime);
    assert!(workers.try_recv().is_err());
}

#[tokio::test]
async fn images_survive_store_recreation() {
    let directory = tempfile::tempdir().unwrap();
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        let bytes = fixture(format);
        let store = FileImageStore::new(directory.path());
        let attachment = store.import(bytes.clone()).await.unwrap();
        assert!(attachment.width == 2 && attachment.height == 3);
        assert!(store.import(bytes.clone()).await.unwrap() == attachment);
        drop(store);
        let store = FileImageStore::new(directory.path());
        assert!(store.read(&attachment).await.unwrap() == bytes);
    }
}

#[tokio::test]
async fn webp_images_are_stored_as_png() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    let original = image::RgbaImage::from_fn(5, 4, |x, y| {
        image::Rgba([x as u8 * 50, y as u8 * 60, 7, 200])
    });
    let mut bytes = Cursor::new(Vec::new());
    original.write_to(&mut bytes, ImageFormat::WebP).unwrap();
    let attachment = store.import(bytes.into_inner()).await.unwrap();
    assert_eq!(attachment.mime_type, "image/png");
    assert_eq!((attachment.width, attachment.height), (5, 4));
    let stored = store.read(&attachment).await.unwrap();
    assert_eq!(image::guess_format(&stored).unwrap(), ImageFormat::Png);
    assert!(image::load_from_memory(&stored).unwrap().into_rgba8() == original);
}

#[test]
fn rejects_webp_above_pixel_limit() {
    let size: u32 = 4000 | (3999 << 14);
    let mut bytes = b"RIFF\x12\0\0\0WEBPVP8L\x05\0\0\0\x2f".to_vec();
    bytes.extend(size.to_le_bytes());
    bytes.push(0);
    let error = convert_to_sendable(bytes).unwrap_err().to_string();
    assert!(error.contains("pixels"), "{error}");
}

#[tokio::test]
async fn rejects_invalid_and_oversized_images() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    assert!(store.import(b"not an image".to_vec()).await.is_err());
    assert!(store.import(b"GIF89a".to_vec()).await.is_err());
    assert!(store.import(vec![0; MAX_IMAGE_BYTES + 1]).await.is_err());
    let mut bytes = fixture(ImageFormat::Png);
    bytes.truncate(bytes.len() / 2);
    let result = store.import(bytes).await;
    assert!(result.is_err());
    assert!(!store.directory.exists());
}

#[tokio::test]
async fn rejects_corrupt_bytes_metadata_and_paths() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    let attachment = store.import(fixture(ImageFormat::Png)).await.unwrap();
    let mut changed = attachment.clone();
    changed.width += 1;
    assert!(store.read(&changed).await.is_err());
    changed = attachment.clone();
    changed.mime_type = "image/jpeg".to_string();
    assert!(store.read(&changed).await.is_err());
    changed.id = "../outside".to_string();
    assert!(store.read(&changed).await.is_err());
    assert!(
        serde_json::from_value::<ImageAttachment>(serde_json::to_value(&changed).unwrap()).is_err()
    );
    changed = attachment.clone();
    changed.id = "0".repeat(64);
    tokio::fs::copy(
        store.directory.join(&attachment.id),
        store.directory.join(&changed.id),
    )
    .await
    .unwrap();
    assert!(store.read(&changed).await.is_err());
    tokio::fs::write(store.directory.join(&attachment.id), b"corruption")
        .await
        .unwrap();
    assert!(store.read(&attachment).await.is_err());
    tokio::fs::remove_file(store.directory.join(&attachment.id))
        .await
        .unwrap();
    assert!(store.read(&attachment).await.is_err());
}

#[test]
fn rejects_images_above_pixel_limit_before_decoding() {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_luma8(4001, 4000)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    assert!(inspect(bytes.get_ref()).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_fifo_and_symlink_blobs_without_blocking() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    let attachment = store.import(fixture(ImageFormat::Png)).await.unwrap();
    let path = store.directory.join(&attachment.id);
    tokio::fs::remove_file(&path).await.unwrap();
    nix::unistd::mkfifo(
        &path,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let read = kraai_test_support::hang_guard(store.read(&attachment))
        .await
        .unwrap();
    assert!(read.is_err());
    tokio::fs::remove_file(&path).await.unwrap();
    let source = directory.path().join("source.png");
    tokio::fs::write(&source, fixture(ImageFormat::Png))
        .await
        .unwrap();
    std::os::unix::fs::symlink(source, path).unwrap();
    assert!(store.read(&attachment).await.is_err());
}

#[tokio::test]
async fn rejects_every_changed_byte_and_wrong_length() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        let bytes = fixture(format);
        let attachment = store.import(bytes.clone()).await.unwrap();
        let path = store.directory.join(&attachment.id);
        for index in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[index] ^= 1;
            std::fs::write(&path, changed).unwrap();
            assert!(store.read(&attachment).await.is_err(), "byte {index}");
        }
        for changed in [
            &bytes[..bytes.len() - 1],
            &[],
            &[bytes.as_slice(), &[0]].concat(),
        ] {
            std::fs::write(&path, changed).unwrap();
            assert!(store.read(&attachment).await.is_err());
        }
        std::fs::write(&path, &bytes).unwrap();
        assert!(store.read(&attachment).await.unwrap() == bytes);
    }
}

#[tokio::test]
async fn rejects_metadata_that_disagrees_with_intact_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        let attachment = store.import(fixture(format)).await.unwrap();
        let other = if format == ImageFormat::Png {
            "image/jpeg"
        } else {
            "image/png"
        };
        for changed in [
            ImageAttachment {
                width: attachment.width + 1,
                ..attachment.clone()
            },
            ImageAttachment {
                height: attachment.height + 1,
                ..attachment.clone()
            },
            ImageAttachment {
                width: attachment.height,
                height: attachment.width,
                ..attachment.clone()
            },
            ImageAttachment {
                mime_type: other.into(),
                ..attachment.clone()
            },
            ImageAttachment {
                byte_length: attachment.byte_length + 1,
                ..attachment.clone()
            },
        ] {
            assert!(store.read(&changed).await.is_err(), "{changed:?}");
        }
        assert!(store.read(&attachment).await.is_ok());
    }
}

#[tokio::test]
async fn rejects_intact_files_that_import_would_not_accept() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    let template = store.import(fixture(ImageFormat::Png)).await.unwrap();
    for bytes in [b"not an image".as_slice(), b"GIF89a\x02\0\x03\0\0\0\0;"] {
        let attachment = ImageAttachment {
            id: digest(bytes).unwrap(),
            byte_length: bytes.len() as u64,
            ..template.clone()
        };
        std::fs::write(store.directory.join(&attachment.id), bytes).unwrap();
        assert!(store.read(&attachment).await.is_err());
    }
}

fn dimensions(bytes: &[u8]) -> (u32, u32) {
    let (_, decoder) = open_decoder(bytes).unwrap();
    decoder.dimensions()
}

#[tokio::test]
async fn oversized_images_are_shrunk_once_and_the_original_is_kept() {
    let bounds = ImageBounds {
        side: 30,
        bytes: 1_000_000,
    };
    for format in [ImageFormat::Png, ImageFormat::Jpeg] {
        let directory = tempfile::tempdir().unwrap();
        let store = FileImageStore::new(directory.path());
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(40, 20)
            .write_to(&mut bytes, format)
            .unwrap();
        let bytes = bytes.into_inner();
        let attachment = store.import(bytes.clone()).await.unwrap();

        let shrunk = store.read_within(&attachment, bounds).await.unwrap();
        assert_eq!(dimensions(&shrunk), (30, 15));
        assert_eq!(image::guess_format(&shrunk).unwrap(), format);
        assert!(store.read(&attachment).await.unwrap() == bytes);

        tokio::fs::remove_file(store.directory.join(&attachment.id))
            .await
            .unwrap();
        assert!(store.read_within(&attachment, bounds).await.unwrap() == shrunk);
    }
}

#[tokio::test]
async fn images_within_the_bounds_are_read_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let store = FileImageStore::new(directory.path());
    let bytes = fixture(ImageFormat::Png);
    let attachment = store.import(bytes.clone()).await.unwrap();
    let bounds = ImageBounds {
        side: 3,
        bytes: attachment.byte_length,
    };
    assert!(store.read_within(&attachment, bounds).await.unwrap() == bytes);
}

#[test]
fn shrinking_continues_until_the_file_is_small_enough() {
    let mut state = 1_u32;
    let noise = image::RgbImage::from_fn(64, 64, |_, _| {
        image::Rgb(std::array::from_fn(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        }))
    });
    let mut bytes = Cursor::new(Vec::new());
    noise.write_to(&mut bytes, ImageFormat::Png).unwrap();
    let bounds = ImageBounds {
        side: 64,
        bytes: 4000,
    };
    let shrunk = shrink(bytes.get_ref(), bounds).unwrap();
    assert!(shrunk.len() <= 4000);
    let (width, height) = dimensions(&shrunk);
    assert!(width == height && (16..64).contains(&width), "{width}");
}

#[test]
fn shrunk_photos_stay_upright() {
    const ROTATE_90: &[u8] = &[
        b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new(&mut bytes);
    image::ImageEncoder::set_exif_metadata(&mut encoder, ROTATE_90.to_vec()).unwrap();
    DynamicImage::new_rgb8(40, 20)
        .write_with_encoder(encoder)
        .unwrap();
    assert_eq!(dimensions(&bytes), (40, 20));
    let bounds = ImageBounds {
        side: 30,
        bytes: 1_000_000,
    };
    assert_eq!(dimensions(&shrink(&bytes, bounds).unwrap()), (15, 30));
}
