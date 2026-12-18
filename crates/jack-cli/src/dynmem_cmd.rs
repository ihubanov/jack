//! `jack dynmem reindex` — rebuild the sqlite transcript index from the flat store (#861).
//!
//! The index is derived: `chunks.jsonl` stays the source of truth, and the index is a rebuildable
//! reading of it. That is what makes a rebuild the answer to every way an index goes wrong — a
//! schema bump, a width table gone stale, a file that reached a partial state — without the
//! transcripts being at risk. The rebuild drops the rows and every `vec0` table and imports again.
//!
//! ## Why this is not `transcript backfill`
//!
//! Different question, different tool. `backfill` fills in missing VECTORS in place; it assumes the
//! index and the flat store already agree. This command assumes they may not, and restarts the
//! index entirely — so it is the repair for a store vitals reports as behind, and the one command
//! that answers the `dynmem-index` row's fix line.
//!
//! It is a no-op notice on the jsonl backend rather than an error: the index is not in use there,
//! but building one is harmless and `--force` lets an operator prepare an index before switching.
//!
//! ## Exit codes
//!
//! `0` rebuilt, or nothing to do · `1` the rebuild failed part-way (the previous index stands, the
//! transaction rolled back) · `2` nothing could be attempted (no store, no config home).

use std::process::ExitCode;

use jack_dynmem::sqlite::{self, Backend};

/// The arguments of `dynmem reindex`.
#[derive(Debug, clap::Args)]
pub(crate) struct DynmemReindexArgs {
    /// Rebuild even though `JACK_DYNMEM_STORE=jsonl` opts out of sqlite and the index is unread.
    #[arg(long = "force")]
    pub force: bool,
}

/// `jack dynmem <verb>`. One verb, a command rather than a flag so a later verb has somewhere to go.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum DynmemCommand {
    /// Rebuild the sqlite transcript index from chunks.jsonl
    #[command(hide = true)]
    Reindex(DynmemReindexArgs),
    /// Report whether the store is ready to switch to sqlite, without changing anything
    #[command(hide = true)]
    Migrate(DynmemMigrateArgs),
}

/// The arguments of `dynmem migrate` (#314).
#[derive(Debug, clap::Args)]
pub(crate) struct DynmemMigrateArgs {
    /// Only measure and report — never write. Currently the only mode; the flag is accepted so a
    /// bare `dynmem migrate` keeps meaning "go" once an act-on-it half exists.
    #[arg(long = "status")]
    pub status: bool,
}

/// Entry point for `jack dynmem <verb>`.
pub(crate) fn run(command: &DynmemCommand) -> ExitCode {
    match command {
        DynmemCommand::Reindex(args) => reindex_cmd(args),
        DynmemCommand::Migrate(args) => migrate_cmd(args),
    }
}

/// `dynmem migrate --status` (#314): the one command that answers "may this store be switched to
/// SQLite", for an operator deciding on a live store.
///
/// READ-ONLY by construction — the index is opened without `prepare`, so no schema is applied, no
/// directory is created, and nothing is repaired. A check that changed what it measures could not be
/// run to find out what state the store is in.
///
/// Exit `0` ready, `1` not ready (the reasons are printed), `2` nothing could be measured at all.
fn migrate_cmd(_args: &DynmemMigrateArgs) -> ExitCode {
    let dir = crate::config_home().join("dynmem");
    if !dir.is_dir() {
        println!(
            "dynmem migrate: no transcript store at {} — nothing has been written yet",
            dir.display()
        );
        return ExitCode::from(2);
    }
    // The marker first, and its absence is a fact rather than a gap: null means the migration was
    // never attempted, which is exactly what a pre-rollout store looks like.
    match jack_dynmem::migration::read(&dir) {
        Some(state) => println!(
            "marker: state={} verified={} imported={} of {} count={} by {} at {}",
            state.state,
            state.verified,
            state.imported,
            state.total,
            state.count,
            state.migrated_by,
            state.started_at
        ),
        None => println!("marker: null (the migration has never been attempted)"),
    }
    let status = jack_dynmem::vector::index_status(&dir);
    if let Some(err) = &status.error {
        println!("index: none — {err}");
    }
    match (status.index_rows, status.store_rows) {
        (Some(index), Some(store)) => {
            println!("count: index={index} store={store} (must be equal)");
        }
        (index, store) => {
            println!(
                "count: index={} store={}",
                index.map_or_else(|| "?".to_string(), |v| v.to_string()),
                store.map_or_else(|| "?".to_string(), |v| v.to_string())
            );
        }
    }
    println!(
        "ids: {} missing from the index, {} extra in it",
        status.missing_from_index.len(),
        status.extra_in_index.len()
    );
    for id in status.missing_from_index.iter().take(5) {
        println!("  missing: {id}");
    }
    for id in status.extra_in_index.iter().take(5) {
        println!("  extra: {id}");
    }
    match (status.vectors_stored, status.vectors_expected) {
        (Some(stored), Some(expected)) => println!("vectors: {stored} stored, {expected} expected"),
        _ => println!("vectors: unmeasured"),
    }
    // The probes are the point of the command: the same real query must rank the same from both
    // stores. Printed in full rather than counted, so a disagreement is diagnosable from here.
    if status.probes.is_empty() {
        println!("probes: none (nothing readable on both sides)");
    }
    for (at, probe) in status.probes.iter().enumerate() {
        println!(
            "probe {}: {}",
            at + 1,
            if probe.agrees() { "agrees" } else { "DIFFERS" }
        );
        println!("  query:  {:?}", preview(&probe.query));
        if !probe.agrees() {
            println!("  index:  {:?}", probe.index);
            println!("  store:  {:?}", probe.store);
        }
    }
    let passed = status.probes.iter().filter(|p| p.agrees()).count();
    println!(
        "probes passed: {passed} of {} (each must agree)",
        status.probes.len()
    );
    if status.is_healthy() {
        println!("verdict: READY");
        ExitCode::SUCCESS
    } else {
        println!("verdict: NOT READY");
        ExitCode::from(1)
    }
}

/// A query, trimmed for one output line — the full text of a chunk is unreadable inline.
fn preview(text: &str) -> String {
    const MAX: usize = 60;
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    format!("{}…", text.chars().take(MAX).collect::<String>())
}

fn reindex_cmd(args: &DynmemReindexArgs) -> ExitCode {
    let home = crate::config_home();
    let dir = home.join("dynmem");
    let jsonl = dir.join("chunks.jsonl");
    if !dir.is_dir() {
        eprintln!(
            "dynmem reindex: no transcript store at {} — a session that has run once creates it",
            dir.display()
        );
        return ExitCode::from(2);
    }
    // The backend is a warning, never a refusal: sqlite is the default since #252, so being on
    // jsonl is the operator's own `JACK_DYNMEM_STORE=jsonl` opt-out rather than an unset switch,
    // and an index built ahead of taking the opt back off is useful. `--force` is how an operator
    // says so without the notice.
    if crate::dynmem_backend() != Backend::Sqlite && !args.force {
        eprintln!(
            "dynmem reindex: JACK_DYNMEM_STORE selects chunks.jsonl, the opt-out from sqlite, so \
             nothing reads this index while the opt-out stands; rebuilding anyway (pass --force to \
             keep this quiet)"
        );
    }
    match jack_dynmem::vector::reindex_safely(&dir, &jsonl) {
        Ok(report) => {
            if let Some(aside) = &report.quarantined {
                eprintln!(
                    "dynmem reindex: the old index was unreadable and has been moved to {} (kept, \
                     not deleted)",
                    aside.display()
                );
            }
            println!(
                "dynmem reindex: rebuilt {} row(s) and {} vector(s) into {} ({} stale vector \
                 table(s) dropped); chunks.jsonl untouched",
                report.imported,
                report.restored_vectors,
                sqlite::index_path(&dir).display(),
                report.dropped_vec_tables
            );
            // #252 requirement 5: a rebuild from the source is the recovery, so the marker it left
            // (`failed`, or a stale `verified` describing the index that was just replaced) must not
            // outlive its cause. Cleared after the rebuild commits: a crash in between leaves the
            // old marker, which is the safe direction — the next start retries rather than trusting
            // a half-written index.
            jack_dynmem::migration::clear(&dir);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("dynmem reindex: {err}");
            ExitCode::from(1)
        }
    }
}
