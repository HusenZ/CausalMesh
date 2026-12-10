//! `causalmesh` command-line interface: a thin layer over `causalmesh-core`.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use causalmesh_core::{Bundle, KeyState, Operation, Replica, VersionVector};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser, Debug)]
#[command(
    name = "causalmesh",
    version,
    about = "CausalMesh peer-to-peer replicated data engine"
)]
struct Cli {
    /// Replica directory.
    #[arg(long, short = 'd', global = true, env = "CAUSALMESH_DIR")]
    dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Initialize a new replica directory with a fresh random replica id.
    Init {
        /// Optional human-readable label (not part of replicated data).
        #[arg(long)]
        name: Option<String>,
    },
    /// Show replica id, name, version vector and history size.
    Info {
        #[arg(long)]
        json: bool,
    },
    /// Write a value. Supersedes every value of KEY this replica has seen.
    Put { key: String, value: String },
    /// Delete a key with an explicit tombstone.
    Delete { key: String },
    /// Read a key (value, deleted, absent, or conflict with all siblings).
    Get {
        key: String,
        #[arg(long)]
        json: bool,
    },
    /// Show the state of all keys (or one key), including siblings and tombstones.
    Inspect {
        key: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List keys with concurrent siblings.
    Conflicts {
        #[arg(long)]
        json: bool,
    },
    /// Show the operation history in causal order.
    History {
        /// Only operations on this key.
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Print this replica's version vector as JSON (input for `export --since`).
    Vv,
    /// Export operations to a bundle file (stdout if --out is omitted).
    Export {
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Only export operations not covered by this version-vector JSON file.
        #[arg(long)]
        since: Option<PathBuf>,
    },
    /// Import a bundle file ("-" for stdin). Atomic and idempotent.
    Import { file: PathBuf },
    /// Two-way synchronize with another local replica directory.
    Sync {
        #[arg(long)]
        peer: PathBuf,
    },
    /// Replay the log and check all invariants against the reference model.
    Verify,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn require_dir(dir: &Option<PathBuf>) -> Result<&Path> {
    match dir {
        Some(d) => Ok(d),
        None => bail!("no replica directory given (use --dir or CAUSALMESH_DIR)"),
    }
}

fn open(dir: &Path) -> Result<Replica> {
    let replica =
        Replica::open(dir).with_context(|| format!("opening replica at {}", dir.display()))?;
    let rec = replica.recovery();
    if rec.truncated_bytes > 0 {
        eprintln!(
            "warning: recovered from torn write: removed {} trailing byte(s) from the operation log",
            rec.truncated_bytes
        );
    }
    if rec.repaired_newline {
        eprintln!("warning: repaired missing newline at end of the operation log");
    }
    Ok(replica)
}

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)?;
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    let dir = require_dir(&cli.dir)?;
    match cli.command {
        Command::Init { name } => {
            let r = Replica::init(dir, name)
                .with_context(|| format!("initializing replica at {}", dir.display()))?;
            println!("initialized replica {} at {}", r.id(), dir.display());
        }
        Command::Info { json } => {
            let r = open(dir)?;
            if json {
                print_json(&json!({
                    "replica_id": r.id(),
                    "name": r.name(),
                    "version_vector": r.version_vector(),
                    "operations": r.history().len(),
                    "keys": r.state().keys().count(),
                    "conflicts": r.conflicts().len(),
                }))?;
            } else {
                println!("replica:    {}", r.id());
                println!("name:       {}", r.name().unwrap_or("-"));
                println!("operations: {}", r.history().len());
                println!("keys:       {}", r.state().keys().count());
                println!("conflicts:  {}", r.conflicts().len());
                println!("vv:         {}", serde_json::to_string(r.version_vector())?);
            }
        }
        Command::Put { key, value } => {
            let mut r = open(dir)?;
            let op = r.put(&key, value)?;
            println!("put {key} @ {}", op.id);
        }
        Command::Delete { key } => {
            let mut r = open(dir)?;
            let before = r.get(&key);
            let op = r.delete(&key)?;
            if matches!(before, KeyState::Absent) {
                eprintln!("note: {key:?} had no known value; tombstone recorded anyway");
            }
            println!("delete {key} @ {}", op.id);
        }
        Command::Get { key, json } => {
            let r = open(dir)?;
            let state = r.get(&key);
            if json {
                print_json(&state)?;
            } else {
                print_state_human(&key, &state, false);
            }
        }
        Command::Inspect { key, json } => {
            let r = open(dir)?;
            let entries: Vec<(String, KeyState)> = match key {
                Some(k) => vec![(k.clone(), r.get(&k))],
                None => r.entries(),
            };
            if json {
                let keys: serde_json::Map<String, serde_json::Value> = entries
                    .iter()
                    .map(|(k, s)| Ok((k.clone(), serde_json::to_value(s)?)))
                    .collect::<Result<_>>()?;
                print_json(&json!({
                    "replica_id": r.id(),
                    "name": r.name(),
                    "version_vector": r.version_vector(),
                    "keys": keys,
                }))?;
            } else {
                println!(
                    "replica {} ({}), {} ops, vv {}",
                    r.id().short(),
                    r.name().unwrap_or("-"),
                    r.history().len(),
                    serde_json::to_string(r.version_vector())?
                );
                if entries.is_empty() {
                    println!("(no keys)");
                }
                for (k, s) in &entries {
                    print_state_human(k, s, true);
                }
            }
        }
        Command::Conflicts { json } => {
            let r = open(dir)?;
            let conflicts = r.conflicts();
            if json {
                let map: serde_json::Map<String, serde_json::Value> = conflicts
                    .iter()
                    .map(|(k, s)| Ok((k.clone(), serde_json::to_value(s)?)))
                    .collect::<Result<_>>()?;
                print_json(&map)?;
            } else if conflicts.is_empty() {
                println!("no conflicts");
            } else {
                for (k, s) in &conflicts {
                    print_state_human(k, s, true);
                }
            }
        }
        Command::History { key, json } => {
            let r = open(dir)?;
            let ops: Vec<&Operation> = r
                .history()
                .iter()
                .filter(|op| key.as_ref().is_none_or(|k| &op.key == k))
                .collect();
            if json {
                print_json(&ops)?;
            } else {
                for op in ops {
                    let what = match op.kind.value() {
                        Some(v) => format!("put {:?} = {v:?}", op.key),
                        None => format!("delete {:?}", op.key),
                    };
                    println!(
                        "{}  {what}  deps={}",
                        op.id,
                        serde_json::to_string(&op.deps)?
                    );
                }
            }
        }
        Command::Vv => {
            let r = open(dir)?;
            print_json(r.version_vector())?;
        }
        Command::Export { out, since } => {
            let r = open(dir)?;
            let since_vv: Option<VersionVector> = since
                .map(|p| -> Result<VersionVector> {
                    let text = fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    serde_json::from_str(&text).context("parsing version vector")
                })
                .transpose()?;
            let bundle = r.export(since_vv.as_ref());
            let text = bundle.to_json()?;
            match out {
                Some(path) => {
                    fs::write(&path, text + "\n")
                        .with_context(|| format!("writing {}", path.display()))?;
                    eprintln!(
                        "exported {} operation(s) to {}",
                        bundle.ops.len(),
                        path.display()
                    );
                }
                None => println!("{text}"),
            }
        }
        Command::Import { file } => {
            let mut r = open(dir)?;
            let text = if file.as_os_str() == "-" {
                let mut s = String::new();
                io::stdin().read_to_string(&mut s)?;
                s
            } else {
                fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?
            };
            let bundle = Bundle::from_json(&text)?;
            let report = r
                .import(&bundle)
                .context("import rejected; nothing was applied")?;
            println!(
                "imported from {}: {} applied, {} duplicate(s)",
                bundle.source.short(),
                report.applied,
                report.duplicates
            );
        }
        Command::Sync { peer } => {
            let mut a = open(dir)?;
            let mut b = open(&peer)?;
            if a.id() == b.id() {
                bail!(
                    "{} and {} are the same replica",
                    dir.display(),
                    peer.display()
                );
            }
            let (into_a, into_b) = a.sync_with(&mut b).context("synchronization failed")?;
            println!(
                "sync {} <-> {}: {} applied here ({} dup), {} applied at peer ({} dup)",
                a.id().short(),
                b.id().short(),
                into_a.applied,
                into_a.duplicates,
                into_b.applied,
                into_b.duplicates
            );
        }
        Command::Verify => {
            let r = open(dir)?;
            match r.verify() {
                Ok(()) => println!(
                    "ok: {} operation(s), {} key(s); all invariants hold",
                    r.history().len(),
                    r.state().keys().count()
                ),
                Err(e) => bail!("verification failed: {e}"),
            }
        }
    }
    Ok(())
}

fn print_state_human(key: &str, state: &KeyState, with_key: bool) {
    let prefix = if with_key {
        format!("{key}: ")
    } else {
        String::new()
    };
    match state {
        KeyState::Absent => println!("{prefix}(absent)"),
        KeyState::Value(v) => {
            if with_key {
                println!("{prefix}{:?}  [{}]", v.value, v.dot);
            } else {
                println!("{}", v.value);
            }
        }
        KeyState::Deleted { tombstones } => {
            let dots: Vec<String> = tombstones.iter().map(ToString::to_string).collect();
            println!("{prefix}(deleted)  [tombstone {}]", dots.join(", "));
        }
        KeyState::Conflict { values, tombstones } => {
            let mut header = format!("{prefix}CONFLICT: {} concurrent value(s)", values.len());
            if !tombstones.is_empty() {
                header.push_str(&format!(" + {} concurrent delete(s)", tombstones.len()));
            }
            println!("{header}");
            for v in values {
                println!("  [{}] {:?}", v.dot, v.value);
            }
            for t in tombstones {
                println!("  [{t}] <deleted>");
            }
        }
    }
}
