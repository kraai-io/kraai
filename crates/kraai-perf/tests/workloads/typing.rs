use baseline_perf::section;
use color_eyre::eyre::{self, Result, ensure};

use crate::fixtures::model::{ModelServer, Reply};
use crate::fixtures::terminal::{FIRST_KEY, Terminal};
use crate::fixtures::{self, runtime, text};

const KEYS: usize = 64;
const REPLY_BYTES: usize = 64 * 1024;
const DRAFT_BYTES: usize = 100 * 1024;
const DRAFT_LINE: &str = "The parser reads the input and keeps the offset of every token in it.\n";
const SHOWN: char = '◆';

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn during_markdown_reply() -> Result<()> {
    type_during(text::markdown(REPLY_BYTES), text::markdown_word).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn during_code_reply() -> Result<()> {
    type_during(text::code(REPLY_BYTES), text::code_word).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn during_table_reply() -> Result<()> {
    type_during(table(REPLY_BYTES), table_word).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn after_long_draft() -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    let server = ModelServer::start(Vec::new()).await?;
    runtime::prepare(directory, &server.url)?;
    let mut terminal = Terminal::spawn(directory, None)?;
    terminal.wait_until_open()?;
    terminal.type_and_wait('é')?;
    let draft = DRAFT_LINE.repeat(DRAFT_BYTES.div_ceil(DRAFT_LINE.len()));
    terminal.press(&format!("\x1b[200~{draft}{SHOWN}\x1b[201~"))?;
    terminal.wait_for(&SHOWN.to_string())?;

    section(|| {
        for key in (FIRST_KEY..).take(KEYS) {
            terminal.type_and_wait(key)?;
        }
        eyre::Ok(())
    })?;

    terminal.terminate()
}

async fn type_during(mut text: String, next_word: fn(usize) -> String) -> Result<()> {
    let directory = fixtures::directory()?;
    let directory = directory.path();
    text.push_str(&format!("{SHOWN}\n"));
    let server = ModelServer::start(vec![Reply::Unfinished { text, next_word }]).await?;
    runtime::prepare(directory, &server.url)?;
    let mut terminal = Terminal::spawn(directory, Some("Stream the fixed reply"))?;
    terminal.wait_for(&SHOWN.to_string())?;
    server.resume();

    let halfway = section(|| {
        let mut halfway = 0;
        for (index, key) in (FIRST_KEY..).take(KEYS).enumerate() {
            if index == KEYS / 2 {
                halfway = terminal.waited();
            }
            terminal.type_and_wait(key)?;
        }
        eyre::Ok(halfway)
    })?;

    ensure!(
        terminal
            .drawn_since(halfway)
            .windows(text::WORD.len())
            .any(|drawn| drawn == text::WORD.as_bytes()),
        "The reply stopped being drawn before typing finished"
    );
    terminal.terminate()
}

fn table(bytes: usize) -> String {
    let mut text = String::from(
        "[docs]: https://example.com/docs\n\n| option | default | source |\n| --- | --- | --- |\n",
    );
    for row in 0_usize.. {
        if text.len() >= bytes {
            break;
        }
        text.push_str(&format!(
            "| `option_{row}` | **{row}** | [reference][docs] |\n"
        ));
    }
    text
}

fn table_word(index: usize) -> String {
    let word = text::WORD;
    if index % 3 == 2 {
        format!("| {word} |\n")
    } else {
        format!("| {word} ")
    }
}
