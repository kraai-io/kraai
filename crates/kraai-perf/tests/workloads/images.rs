use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use baseline_perf::section_async;
use color_eyre::eyre::{Result, ensure};
use kraai_persistence::Persistence;
use kraai_types::{ContentPart, ConversationItem, MessageContent};
use png::{BitDepth, ColorType, Encoder};

use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::{self, history, runtime};

const IMAGES: usize = 4;
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;

#[tokio::test]
async fn turn() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(vec![Reply::Text("Done.".into())])?;
    runtime::prepare(directory, &server.url)?;
    enable(directory)?;
    let persistence = Persistence::open(&history::database(directory)).await?;
    let mut parts = Vec::with_capacity(IMAGES);
    for index in 0..IMAGES {
        let image = persistence.images().import(screenshot(index)?).await?;
        parts.push(ContentPart::Image { image });
    }
    drop(persistence);
    let contents = vec![
        ConversationItem::User {
            content: MessageContent(parts),
        },
        history::content(1, 16),
    ];
    let session = history::store(directory, contents, None).await?;
    let handle = runtime::start(directory).await?;

    section_async(runtime::run_turn(&handle, &session)).await?;

    let prompts = server.prompts().await;
    ensure!(
        prompts.len() == 1
            && prompts
                .iter()
                .all(|prompt| { prompt.matches("data:image/png;base64,").count() == IMAGES }),
        "The request did not carry every image"
    );
    runtime::shutdown(handle).await
}

pub(crate) fn enable(directory: &Path) -> Result<()> {
    OpenOptions::new()
        .append(true)
        .open(kraai_perf::provider_config(directory))?
        .write_all(b"supports_images = true\n")?;
    Ok(())
}

pub(crate) fn screenshot(index: usize) -> Result<Vec<u8>> {
    let seed = u32::try_from(index)?.wrapping_mul(0x9e37_79b9);
    let pixels: Vec<u8> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let cell =
                (x / 8).wrapping_mul(0x0100_0193) ^ (y / 16).wrapping_mul(0x85eb_ca6b) ^ seed;
            let [red, green, blue, _] = cell.wrapping_mul(0xc2b2_ae35).to_le_bytes();
            [red, green, blue]
        })
        .collect();
    let mut png = Vec::new();
    let mut encoder = Encoder::new(&mut png, WIDTH, HEIGHT);
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(BitDepth::Eight);
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(png)
}
