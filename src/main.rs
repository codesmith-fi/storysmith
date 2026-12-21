mod db;
mod mcp;
mod model;
mod web;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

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
    Mcp,
    /// Start the built-in local Web UI.
    Ui {
        /// Port to bind on 127.0.0.1.
        #[arg(long, default_value_t = 3030)]
        port: u16,
    },
}

fn default_db_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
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
        Command::Mcp => {
            eprintln!(
                "storysmith mcp v{} starting (db={})",
                env!("CARGO_PKG_VERSION"),
                db_path.display()
            );
            mcp::run_stdio(db).await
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
