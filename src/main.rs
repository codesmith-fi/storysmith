mod attach;
mod content;
mod db;
mod mcp;
mod model;
mod web;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::attach::AttachPolicy;
use crate::db::Database;

#[derive(Parser)]
#[command(name = "storysmith", version, about = "SQLite-backed task manager with MCP stdio server and Web UI")]
struct Cli {
    /// Path to the SQLite database file.
    #[arg(long, env = "TASKMANAGER_DB", global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the MCP JSON-RPC 2.0 server over stdio.
    Mcp {
        /// Directory that files may be attached from (repeatable). Without any,
        /// file attachments are disabled. Also reads TASKMANAGER_ATTACH_DIRS
        /// (`:`-separated on Unix, `;`-separated on Windows).
        #[arg(long = "attach-dir")]
        attach_dirs: Vec<PathBuf>,
    },
    /// Start the built-in local Web UI.
    Ui {
        /// Port to bind on 127.0.0.1.
        #[arg(long, default_value_t = 3030)]
        port: u16,
    },
}

fn resolve_attach_dirs(cli_dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    if !cli_dirs.is_empty() {
        return cli_dirs;
    }
    std::env::var_os("TASKMANAGER_ATTACH_DIRS")
        .map(|raw| std::env::split_paths(&raw).collect())
        .unwrap_or_default()
}

fn default_db_path() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("taskmanager")
            .join("tasks.db");
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local_app_data)
            .join("taskmanager")
            .join("tasks.db");
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(user_profile)
            .join(".local")
            .join("share")
            .join("taskmanager")
            .join("tasks.db");
    }
    PathBuf::from("tasks.db")
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let db_path = cli.db.unwrap_or_else(default_db_path);

    let db = match Database::open(&db_path) {
        Ok(db) => db,
        Err(err) => {
            eprintln!("storysmith: failed to open database {}: {err}", db_path.display());
            std::process::exit(1);
        }
    };

    let result = match cli.command {
        Command::Mcp { attach_dirs } => {
            eprintln!(
                "storysmith mcp v{} starting (db={})",
                env!("CARGO_PKG_VERSION"),
                db_path.display()
            );
            let (policy, warnings) = AttachPolicy::new(resolve_attach_dirs(attach_dirs));
            for warning in warnings {
                eprintln!("storysmith mcp: {warning}");
            }
            eprintln!("storysmith mcp: attachment directories: {:?}", policy.dirs());
            mcp::run_stdio(db, policy).await
        }
        Command::Ui { port } => {
            eprintln!(
                "storysmith ui v{} starting (db={})",
                env!("CARGO_PKG_VERSION"),
                db_path.display()
            );
            web::serve(db, port).await
        }
    };

    if let Err(err) = result {
        eprintln!("storysmith: {err}");
        std::process::exit(1);
    }
}
