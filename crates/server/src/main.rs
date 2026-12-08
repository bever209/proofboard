use clap::Parser;
use proofboard_server::{router_with, serve, store::Store, COMPACT_EVERY};

/// Proofboard sync server.
#[derive(Parser)]
struct Args {
    /// Address to listen on.
    #[arg(long, env = "PROOFBOARD_ADDR", default_value = "127.0.0.1:8080")]
    addr: String,
    /// SQLite database file (single-server mode).
    #[arg(long, env = "PROOFBOARD_DB", default_value = "proofboard.db")]
    db: String,
    /// Redis URL. When set, boards are stored in Redis Streams and several
    /// servers can share them.
    #[arg(long, env = "PROOFBOARD_REDIS")]
    redis: Option<String>,
    /// Keep everything in memory (nothing survives a restart).
    #[arg(long)]
    memory: bool,
    /// Skip fsync in SQLite. Faster, but a power cut can lose recent edits.
    #[arg(long)]
    no_sync: bool,
    /// Snapshot a board and drop its op history every this many ops. 0 keeps
    /// all history and replays it to joining clients (no snapshots at all).
    #[arg(long, default_value_t = COMPACT_EVERY)]
    compact_every: usize,
    /// Shrink the SQLite file after compaction. Costs some tail latency;
    /// without it, freed space is reused instead. Set when creating the file.
    #[arg(long)]
    reclaim_space: bool,
    /// Built web app to serve (web/dist).
    #[arg(long, env = "PROOFBOARD_STATIC")]
    static_dir: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let a = Args::parse();
    let (store, what) = if a.memory {
        (Store::memory(), "memory".to_string())
    } else if let Some(url) = &a.redis {
        (Store::redis(url).await?, "redis".to_string())
    } else {
        (
            Store::sqlite_with(&a.db, !a.no_sync, a.reclaim_space)?,
            format!("sqlite {}", a.db),
        )
    };
    let (addr, h) = serve(
        &a.addr,
        router_with(store, a.static_dir.as_deref(), a.compact_every),
    )
    .await?;
    tracing::info!("proofboard listening on http://{addr} (storage: {what})");
    h.await?;
    Ok(())
}
