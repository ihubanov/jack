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
}

/// Entry point for `jack dynmem reindex`.
pub(crate) fn run(command: &DynmemCommand) -> ExitCode {
    match command {
        DynmemCommand::Reindex(args) => reindex_cmd(args),
    }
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
    match sqlite::reindex_from_jsonl(&dir, &jsonl) {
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
