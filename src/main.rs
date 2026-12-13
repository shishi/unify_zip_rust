use clap::Parser;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use unify_zip::config::Config;
use unify_zip::processor::ArchiveProcessor;

#[derive(Parser, Debug)]
#[command(name = "unify_zip")]
#[command(
    about = "ZIP-only archive normalization: filters entries, removes redundant wrapper folders, and rewrites archives atomically"
)]
#[command(version)]
struct Args {
    /// Input ZIP files or directories to process
    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// Configuration file (default: unify_zip.ini next to the executable,
    /// falling back to built-in defaults when it does not exist)
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Enable verbose logging
    #[arg(short, long)]
    verbose: bool,

    /// Show the planned conversion without modifying anything
    #[arg(short = 'n', long)]
    dry_run: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();

    let log_level = if args.verbose { "debug" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(log_level)).init();

    let (config_path, explicit) = match &args.config {
        Some(p) => (p.clone(), true),
        None => {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."));
            (exe_dir.join("unify_zip.ini"), false)
        }
    };

    let config = match if explicit {
        Config::load(&config_path)
    } else {
        Config::load_or_default(&config_path)
    } {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: invalid configuration: {e:#}");
            return ExitCode::from(1);
        }
    };
    for warning in &config.warnings {
        eprintln!("warning: {warning}");
    }

    let dry_run = args.dry_run;
    let exits_immediately = config.exits_immediately;
    let processor = ArchiveProcessor::new(config, dry_run);
    let summary = processor.process_inputs(&args.inputs);
    summary.print(dry_run);

    // Interactive terminals wait once for Enter unless ExitsImmediately=1.
    // Non-interactive runs, CI, and dry-runs never wait. (clap handles
    // --help/--version before this point, so they never wait either.)
    let all_protected = summary.protected > 0
        && summary.converted == 0
        && summary.planned == 0
        && summary.already_normalized == 0
        && summary.metadata_updated == 0
        && summary.empty_after_filter == 0
        && summary.failed == 0;
    let in_ci = std::env::var_os("CI").is_some();
    if !exits_immediately && !dry_run && !in_ci && !all_protected && std::io::stdin().is_terminal()
    {
        print!("\nPress Enter to exit...");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }

    if summary.has_failures() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
