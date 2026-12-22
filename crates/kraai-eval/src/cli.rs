mod display;
mod in_house;
mod pricing;
mod proxy;
mod proxy_bridge;
mod tasks;
mod terminal_bench;
mod viewer;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use color_eyre::eyre::{Result, ensure};
use kraai_eval::{
    EvalRoot, HarnessDir, HarnessProfile, ModelPrice, ModelProxyRequest, Prices, ResolvedHarness,
};
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(
    about = "Run agent benchmarks and keep every attempt under ~/.kraai/eval",
    after_help = "Examples:\n  kraai-eval run in-house --harness evals/harnesses/kraai-openai-responses.toml --model MODEL --reasoning high --tasks 3 --attempts 5 --price-input 10 --price-output 50\n  kraai-eval run terminal-bench --harness evals/harnesses/codex.toml --model MODEL --tasks 20\n  kraai-eval check in-house repository-repair\n  kraai-eval view\n\nRerunning the same command resumes it. Raising --tasks or --attempts only runs the new attempts. A model needs a saved price before it runs; --price-* flags save it in prices.json for every later run. Harnesses with proxy = \"openai\" or \"anthropic\" forward to KRAAI_EVAL_BASE_URL with the key in KRAAI_EVAL_API_KEY; both must be set. Anthropic keys that are not scoped to one workspace also need KRAAI_EVAL_ANTHROPIC_WORKSPACE_ID."
)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Results directory; defaults to ~/.kraai/eval"
    )]
    eval_dir: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Task directory for in-house or testing; defaults to evals/tasks/<benchmark> or the bundled tasks"
    )]
    tasks_dir: Option<PathBuf>,
    #[arg(long, global = true, help = "Print machine-readable JSON to stdout")]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Run a benchmark, resuming any saved attempts for the same harness")]
    Run(Box<RunArgs>),
    #[command(
        about = "Verify tasks without a model: baselines must fail and reference solutions pass"
    )]
    Check(CheckArgs),
    #[command(about = "Open saved results in a local browser")]
    View(viewer::ViewerArgs),
    #[command(
        hide = true,
        about = "Run a credential proxy until stdin closes; writes private readiness and public metrics files"
    )]
    Proxy(Box<proxy::ProxyArgs>),
    #[command(
        hide = true,
        name = kraai_eval::PROXY_BRIDGE_COMMAND,
        about = "Run a command in the evaluation sandbox with a loopback port forwarded to the model proxy socket"
    )]
    ProxyBridge(proxy_bridge::ProxyBridgeArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Benchmark {
    InHouse,
    Testing,
    TerminalBench,
}

impl Benchmark {
    fn directory(self) -> &'static str {
        match self {
            Self::InHouse => "in-house",
            Self::Testing => "testing",
            Self::TerminalBench => "terminal-bench-4.1.0",
        }
    }

    fn web(self) -> bool {
        match self {
            Self::InHouse | Self::Testing => false,
            Self::TerminalBench => true,
        }
    }
}

#[derive(Debug, Args)]
struct RunArgs {
    benchmark: Benchmark,
    #[arg(long, help = "Model ID passed to the harness")]
    model: String,
    #[arg(
        long,
        help = "Reasoning effort, passed through the harness profile's reasoning_args"
    )]
    reasoning: Option<String>,
    #[arg(
        long,
        help = "Harness TOML profile, such as evals/harnesses/kraai-openai-responses.toml",
        long_help = "Harness TOML profile with schema_version = 1, name, program, and args. Arguments support {model}, {prompt}, {workspace}, and {base_url}, the model proxy's URL. files maps paths relative to the agent's home directory to file contents that support {model} and {base_url}. env maps environment variable names to values that support {model}, {base_url}, and {api_key}, the model proxy's per-run token. reasoning_args use {reasoning} and go before args when --reasoning is set; reasoning_files use {reasoning} and are only written then. Terminal-bench allows web access and passes web_args before args. In-house and testing do not and pass no_web_args instead. Set proxy to none, openai, anthropic, or codex_subscription. openai and anthropic forward requests to KRAAI_EVAL_BASE_URL with the key from KRAAI_EVAL_API_KEY, and both must be set. anthropic also sends KRAAI_EVAL_ANTHROPIC_WORKSPACE_ID as the workspace when it is set. codex_subscription uses the Codex login saved by Kraai. Kraai profiles set kraai_provider to openai-responses with proxy = \"openai\", anthropic-messages with proxy = \"anthropic\", or openai-codex with proxy = \"codex_subscription\"; the eval writes Kraai's provider config, sets the token variable it reads, and fills {provider_id} and {provider_config}. Relative executable paths resolve from the profile directory; bare names resolve on PATH. See evals/harnesses for examples."
    )]
    harness: PathBuf,
    #[arg(
        long,
        help = "Override the profile's executable, useful for a local build"
    )]
    runner: Option<PathBuf>,
    #[arg(
        long,
        value_parser = clap::value_parser!(u64).range(1..),
        help = "Number of tasks, cheapest first; in-house and testing default to every task, terminal-bench requires it"
    )]
    tasks: Option<u64>,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    attempts: u64,
    #[arg(
        long,
        help = "Terminal-Bench only: IP address where benchmark containers can reach this machine; detected from Podman or Docker by default"
    )]
    proxy_host: Option<String>,
    #[arg(
        long,
        value_parser = clap::value_parser!(u64).range(1..),
        help = "Terminal-Bench only: number of trials to run at once [default: 1]"
    )]
    concurrency: Option<u64>,
    #[arg(
        long,
        default_value_t = 0,
        help = "How many attempts of each task may be discarded and run again after a provider or eval failure ends them"
    )]
    max_reruns: u64,
    #[command(flatten)]
    pricing: pricing::PricingArgs,
    #[arg(long, help = "Print the resolved plan without calling a model")]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct CheckArgs {
    benchmark: Benchmark,
    #[arg(help = "Task names to check; defaults to every task")]
    tasks: Vec<String>,
}

struct Prepared {
    root: EvalRoot,
    profile: HarnessProfile,
    model_proxy: Option<ModelProxyRequest>,
    harness: ResolvedHarness,
    directory: HarnessDir,
    price: ModelPrice,
    prices: Prices,
}

pub(super) fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let eval_dir = || cli.eval_dir.clone().map_or_else(EvalRoot::default_path, Ok);
    let tasks_dir = |benchmark: Benchmark| {
        cli.tasks_dir
            .clone()
            .unwrap_or_else(|| tasks::default_directory(benchmark.directory()))
    };
    match cli.command {
        Command::Run(args) => {
            let prepared = prepare(&args, &eval_dir()?)?;
            match args.benchmark {
                benchmark @ (Benchmark::InHouse | Benchmark::Testing) => {
                    in_house::run(*args, prepared, &tasks_dir(benchmark), cli.json)
                }
                Benchmark::TerminalBench => terminal_bench::run(*args, prepared, cli.json),
            }
        }
        Command::Check(args) => match args.benchmark {
            benchmark @ (Benchmark::InHouse | Benchmark::Testing) => {
                in_house::check(&tasks_dir(benchmark), &args.tasks, cli.json)
            }
            Benchmark::TerminalBench => {
                terminal_bench::check(&EvalRoot::open(&eval_dir()?)?, &args.tasks)
            }
        },
        Command::View(args) => viewer::execute(args, eval_dir()?, cli.json),
        Command::Proxy(args) => proxy::execute(*args),
        Command::ProxyBridge(args) => proxy_bridge::execute(args),
    }
}

fn prepare(args: &RunArgs, eval_dir: &std::path::Path) -> Result<Prepared> {
    let profile = HarnessProfile::load(&args.harness)?;
    ensure!(
        args.benchmark == Benchmark::TerminalBench || args.proxy_host.is_none(),
        "--proxy-host only applies to terminal-bench"
    );
    ensure!(
        args.benchmark == Benchmark::TerminalBench || args.concurrency.is_none(),
        "--concurrency only applies to terminal-bench"
    );
    if args.benchmark == Benchmark::TerminalBench {
        ensure!(
            profile.has_model_proxy(),
            "terminal-bench needs a harness with a model proxy for usage accounting"
        );
        ensure!(args.tasks.is_some(), "terminal-bench needs --tasks N");
    }
    let harness = profile.resolve(
        &args.model,
        args.reasoning.as_deref(),
        args.benchmark.web(),
        args.runner.as_deref(),
    )?;
    let model_proxy = if args.dry_run {
        None
    } else {
        profile.model_proxy()?
    };
    let root = EvalRoot::open(eval_dir)?;
    let directory = root.harness_dir(
        args.benchmark.directory(),
        &kraai_eval::model_dir(&harness.model, harness.reasoning.as_deref()),
        &harness.name,
        &harness.version,
    )?;
    let price = model_price(&root, &harness.model, args)?;
    Ok(Prepared {
        prices: Prices::load(root.path())?,
        root,
        profile,
        model_proxy,
        harness,
        directory,
        price,
    })
}

fn model_price(root: &EvalRoot, model: &str, args: &RunArgs) -> Result<ModelPrice> {
    let saved = root.model_price(model)?;
    let Some(price) = args.pricing.price() else {
        return saved.ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "{model} has no saved price; pass --price-input and --price-output in USD per million tokens to save one"
            )
        });
    };
    price.rates()?;
    if saved != Some(price) && !args.dry_run {
        root.save_model_price(model, price)?;
        let mut stderr = std::io::stderr().lock();
        match saved {
            Some(saved) => writeln!(
                stderr,
                "Replaced the price for {model}, was {saved}, now {price}"
            )?,
            None => writeln!(stderr, "Saved the price for {model}: {price}")?,
        }
    }
    Ok(price)
}

fn lock(root: &EvalRoot, directory: &HarnessDir) -> Result<kraai_io::lock::FileLock> {
    let path = root.lock_path(directory);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    kraai_io::lock::FileLock::try_acquire(file).map_err(|error| {
        color_eyre::eyre::eyre!("{} is already running: {error}", directory.path.display())
    })
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn exit_code(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests;
