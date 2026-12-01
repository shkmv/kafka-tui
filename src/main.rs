use std::io;
use std::path::PathBuf;

use clap::Parser;
use crossterm::{
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;

use kafka_tui::app::App;

#[derive(Parser, Debug)]
#[command(
    name = "kafka-tui",
    author,
    version,
    about = "A Terminal User Interface for Apache Kafka",
    long_about = None
)]
struct Args {
    /// Verbosity level (-v, -vv, -vvv)
    #[arg(short, long, action = clap::ArgAction::Count)]
    verbose: u8,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // Setup logging — guard must live until app exits
    let _log_guard = setup_logging(args.verbose)?;

    enable_raw_mode()?;
    let _terminal_mode = TerminalMode;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Hide cursor
    terminal.hide_cursor()?;

    App::new().run(&mut terminal).await?;
    Ok(())
}

struct TerminalMode;

impl Drop for TerminalMode {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

fn setup_logging(verbosity: u8) -> anyhow::Result<tracing_appender::non_blocking::WorkerGuard> {
    let log_level = match verbosity {
        0 => tracing::Level::WARN,
        1 => tracing::Level::INFO,
        2 => tracing::Level::DEBUG,
        _ => tracing::Level::TRACE,
    };

    // For now, log to a file in the data directory
    let log_dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kafka-tui")
        .join("logs");

    std::fs::create_dir_all(&log_dir)?;

    let file_appender = tracing_appender::rolling::daily(&log_dir, "kafka-tui.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    tracing_subscriber::fmt()
        .with_writer(non_blocking)
        .with_ansi(false)
        .with_max_level(log_level)
        .init();

    tracing::info!("Kafka TUI starting, log level: {:?}", log_level);

    Ok(guard)
}
