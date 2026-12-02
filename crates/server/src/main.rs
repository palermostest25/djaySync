//! `djaysync-server` — serve the API, or run local admin commands.
//! Admin commands run inside the container via `docker compose exec`.

use clap::{Parser, Subcommand};
use djaysync_server::{auth, store, AppState, Config};
use rusqlite::{params, OptionalExtension};
use std::io::Write;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "djaysync-server",
    version,
    about = "djaySync rendezvous and media server"
)]
struct Cli {
    /// Optional TOML config file; DJAYSYNC_* environment variables override it.
    #[arg(long, env = "DJAYSYNC_CONFIG", global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the server (default).
    Serve,
    /// Exit 0 if the local server answers /readyz (container health check).
    Healthcheck,
    /// Print the effective configuration (no secrets exist in it).
    ShowConfig,
    #[command(subcommand)]
    Admin(Admin),
}

#[derive(Subcommand)]
enum Admin {
    /// Print a one-time, 30-minute token for creating the first admin from
    /// the djaySync app. Only works while no admin exists.
    BootstrapToken,
    /// Create an account interactively (password read from the terminal or
    /// from stdin when not a TTY).
    CreateUser {
        username: String,
        #[arg(long)]
        admin: bool,
    },
    ResetPassword {
        username: String,
    },
    DisableUser {
        username: String,
    },
    EnableUser {
        username: String,
    },
    ListUsers,
    /// Revoke every session of a user.
    RevokeSessions {
        username: String,
    },
    /// Consistent online backup of the database (SQLite backup API).
    Backup {
        /// Destination file (default: <backup_dir>/server-<timestamp>.sqlite3)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Storage, queue and revision statistics (no private content).
    Stats,
    /// Run maintenance (expire uploads, collect blobs) once.
    Gc,
}

fn init_tracing(cfg: &Config) {
    let filter =
        tracing_subscriber::EnvFilter::try_new(&cfg.log_level).unwrap_or_else(|_| "info".into());
    let b = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    if cfg.log_json {
        b.json().init();
    } else {
        b.init();
    }
}

fn read_password(prompt: &str) -> anyhow::Result<String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        let a = rpassword::prompt_password(prompt)?;
        let b = rpassword::prompt_password("Repeat: ")?;
        if a != b {
            anyhow::bail!("passwords do not match");
        }
        Ok(a)
    } else {
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok(s.trim_end_matches(['\r', '\n']).to_string())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load(cli.config.as_deref())?;
    match cli.cmd.unwrap_or(Cmd::Serve) {
        Cmd::Serve => {
            init_tracing(&cfg);
            for d in [&cfg.media_dir, &cfg.transit_dir, &cfg.backup_dir] {
                std::fs::create_dir_all(d).map_err(|e| {
                    anyhow::anyhow!("cannot create {}: {e}. Check that the storage folder is owned by the container's user.", d.display())
                })?;
            }
            let db = store::Db::open(&cfg.db_path)?;
            // First run: print a one-time setup code to the log so the operator
            // can create the first admin from the web page without a shell.
            let admins: i64 = db.with(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM accounts WHERE is_admin = 1",
                    [],
                    |r| r.get(0),
                )?)
            })?;
            if admins == 0 {
                let token = auth::random_token("dsb_");
                db.with(|c| {
                    c.execute(
                        "INSERT INTO bootstrap_tokens (token_hash, expires_at) VALUES (?1, ?2)",
                        params![auth::token_hash(&token), store::now() + 24 * 3600],
                    )?;
                    Ok(())
                })?;
                tracing::warn!(
                    "FIRST-TIME SETUP: open {}/admin/ (or http://<this-server>:8080) and enter this setup code: {token}  (valid 24 hours, single use)",
                    cfg.public_url()
                );
            }
            let listener = tokio::net::TcpListener::bind(&cfg.listen).await?;
            tracing::info!(listen = %cfg.listen, public_url = %cfg.public_url(), media = ?cfg.media_mode, "djaySync server starting");
            let state = AppState::new(cfg, db);
            djaysync_server::serve(state, listener).await
        }
        Cmd::Healthcheck => {
            let addr = cfg.listen.replace("0.0.0.0", "127.0.0.1");
            let mut s = std::net::TcpStream::connect(&addr)?;
            s.set_read_timeout(Some(std::time::Duration::from_secs(4)))?;
            write!(
                s,
                "GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )?;
            let mut buf = [0u8; 64];
            let n = std::io::Read::read(&mut s, &mut buf)?;
            let line = String::from_utf8_lossy(&buf[..n]);
            if line.starts_with("HTTP/1.1 200") {
                Ok(())
            } else {
                anyhow::bail!("not ready: {}", line.lines().next().unwrap_or(""))
            }
        }
        Cmd::ShowConfig => {
            println!("{}", toml::to_string_pretty(&cfg)?);
            Ok(())
        }
        Cmd::Admin(a) => admin(cfg, a).await,
    }
}

async fn admin(cfg: Config, a: Admin) -> anyhow::Result<()> {
    let db = store::Db::open(&cfg.db_path)?;
    match a {
        Admin::BootstrapToken => {
            let admins: i64 = db.with(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM accounts WHERE is_admin = 1",
                    [],
                    |r| r.get(0),
                )?)
            })?;
            if admins > 0 {
                anyhow::bail!("an admin account already exists; use `admin create-user` instead");
            }
            let token = auth::random_token("dsb_");
            db.with(|c| {
                c.execute(
                    "INSERT INTO bootstrap_tokens (token_hash, expires_at) VALUES (?1, ?2)",
                    params![auth::token_hash(&token), store::now() + 1800],
                )?;
                Ok(())
            })?;
            println!("{token}");
            eprintln!("One-time admin setup token (valid 30 minutes). Enter it in djaySync → Connect to server → Set up a new server.");
        }
        Admin::CreateUser { username, admin } => {
            auth::validate_username(&username).map_err(|e| anyhow::anyhow!(e.message))?;
            let pw = read_password("Password: ")?;
            auth::validate_password(&pw).map_err(|e| anyhow::anyhow!(e.message))?;
            let hash = auth::hash_password(&pw)?;
            db.with(|c| {
                c.execute(
                    "INSERT INTO accounts (id, username, password_hash, is_admin, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![djaysync_core::AccountId::new().to_string(), username, hash, admin, store::now()],
                )?;
                Ok(())
            })?;
            eprintln!("created {username}");
        }
        Admin::ResetPassword { username } => {
            let pw = read_password("New password: ")?;
            auth::validate_password(&pw).map_err(|e| anyhow::anyhow!(e.message))?;
            let hash = auth::hash_password(&pw)?;
            let n = db.with(|c| {
                let tx = c.transaction()?;
                let n = tx.execute("UPDATE accounts SET password_hash = ?1 WHERE username = ?2", params![hash, username])?;
                tx.execute("UPDATE tokens SET revoked = 1 WHERE account_id = (SELECT id FROM accounts WHERE username = ?1)", [&username])?;
                tx.commit()?;
                Ok(n)
            })?;
            anyhow::ensure!(n == 1, "no such user");
            eprintln!("password reset; existing sessions revoked");
        }
        Admin::DisableUser { username } => {
            let n = db.with(|c| {
                Ok(c.execute(
                    "UPDATE accounts SET disabled = 1 WHERE username = ?1",
                    [&username],
                )?)
            })?;
            anyhow::ensure!(n == 1, "no such user");
        }
        Admin::EnableUser { username } => {
            let n = db.with(|c| {
                Ok(c.execute(
                    "UPDATE accounts SET disabled = 0 WHERE username = ?1",
                    [&username],
                )?)
            })?;
            anyhow::ensure!(n == 1, "no such user");
        }
        Admin::ListUsers => {
            db.with(|c| {
                let mut st = c.prepare("SELECT username, is_admin, disabled, created_at FROM accounts ORDER BY created_at")?;
                let mut rows = st.query([])?;
                while let Some(r) = rows.next()? {
                    println!(
                        "{}\t{}\t{}\t{}",
                        r.get::<_, String>(0)?,
                        if r.get::<_, bool>(1)? { "admin" } else { "user" },
                        if r.get::<_, bool>(2)? { "disabled" } else { "active" },
                        store::rfc3339(r.get(3)?)
                    );
                }
                Ok(())
            })?;
        }
        Admin::RevokeSessions { username } => {
            let n = db.with(|c| {
                let id: Option<String> = c
                    .query_row(
                        "SELECT id FROM accounts WHERE username = ?1",
                        [&username],
                        |r| r.get(0),
                    )
                    .optional()?;
                let id = id.ok_or_else(|| anyhow::anyhow!("no such user"))?;
                Ok(c.execute("UPDATE tokens SET revoked = 1 WHERE account_id = ?1", [id])?)
            })?;
            eprintln!("revoked {n} tokens");
        }
        Admin::Backup { out } => {
            let out = out.unwrap_or_else(|| {
                cfg.backup_dir
                    .join(format!("server-{}.sqlite3", store::now()))
            });
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            db.backup_to(&out)?;
            println!("{}", out.display());
            eprintln!("Database backup written and integrity-checked. Back up the media dataset after this file (see docs/NAS_SETUP.md).");
        }
        Admin::Stats => {
            let v = db.with(|c| {
                let q = |sql: &str| -> anyhow::Result<i64> { Ok(c.query_row(sql, [], |r| r.get(0))?) };
                Ok(serde_json::json!({
                    "accounts": q("SELECT COUNT(*) FROM accounts")?,
                    "playlists": q("SELECT COUNT(*) FROM playlists WHERE deleted = 0")?,
                    "events": q("SELECT COUNT(*) FROM events")?,
                    "max_revision": q("SELECT COALESCE(MAX(revision),0) FROM playlists")?,
                    "open_uploads": q("SELECT COUNT(*) FROM uploads WHERE state = 'open'")?,
                    "transit_reserved_bytes": q("SELECT COALESCE(SUM(size),0) FROM uploads WHERE state = 'open'")?,
                    "media_bytes": q("SELECT COALESCE(SUM(size),0) FROM blobs")?,
                    "unreferenced_blobs": q("SELECT COUNT(*) FROM blobs WHERE refcount <= 0")?,
                    "media_quota_bytes": cfg.media_quota_bytes,
                    "transit_quota_bytes": cfg.transit_quota_bytes,
                    "integrity": c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))?,
                }))
            })?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Admin::Gc => {
            let state = AppState::new(cfg, db);
            let r = djaysync_server::gc::collect(&state)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            println!("{r:?}");
        }
    }
    Ok(())
}
