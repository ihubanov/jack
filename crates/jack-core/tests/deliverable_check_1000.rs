//! #1000 (fault 1): axis E must not demand a file that is only an **option** of a command, nor a
//! word **inside** a command the request orders the run to run.
//!
//! The observed defect: a print-mode request whose whole content was "run exactly this Bash
//! command and report its output: grep -rl --include=*.rs needle d" was refused sixteen times on
//! `<cwd>/--include=*.rs — does not exist`, until the model gave in and created a file with that
//! literal name.
//!
//! Two causes, both in the extractor. The tokenizer trimmed sentence punctuation only, so
//! `--include=*.rs` survived whole and the closed extension list saw its `.rs`; and the request's
//! own "report its **output**" put an output verb in the same clause as the command's arguments, so
//! the clause rule could not refuse them either.
//!
//! The rows are driven through the public extractor, not the agent loop: the defect is entirely in
//! what the task statement is read to name. The lane's `debug.txt` carries the sixteen refusals;
//! the request text below is that log's opening turn, verbatim.
//!
//! The other direction is covered too, so the new rule cannot clear a real deliverable: a file the
//! command WRITES itself (`> f`, `-o f`, `tee f`) stays one, and so does a file the request names
//! again as a result outside the command.

use jack_core::deliverable_check::{Deliverable, TaskDeliverables, CORPUS_ENV, OUT_ENV};

/// The file paths a task statement names as deliverables, in the order it named them.
fn files(text: &str) -> Vec<String> {
    TaskDeliverables::from_text(text)
        .items
        .into_iter()
        .filter_map(|item| match item {
            Deliverable::File { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

/// A word beginning with `-` is an option of a command, never a file the run must deliver.
#[test]
fn a_dash_word_is_an_option_and_never_a_deliverable() {
    // The operator's request, verbatim from the observation.
    let observed = "Run exactly this Bash command and nothing else, then report its output \
                    verbatim: grep -rl --include=*.rs needle d";
    assert_eq!(
        files(observed),
        Vec::<String>::new(),
        "#1000: the request names no file, so nothing may be demanded"
    );

    // Not special-cased to `--include`: any dash word carrying a known extension is an option.
    for text in [
        "Run exactly this command and report its output: grep -rl --exclude=*.md needle d",
        "Run exactly this command and report its output verbatim: ls --hide=*.o",
        "Run exactly this command and report its output: find . -name=*.txt",
    ] {
        assert_eq!(
            files(text),
            Vec::<String>::new(),
            "#1000: {text:?} names no file"
        );
    }
}

/// The same for a word INSIDE a command the request orders to run — in backquotes, or after a
/// `command:` up to the end of its line. Those words are the command's own arguments.
#[test]
fn a_word_inside_a_quoted_command_is_not_a_deliverable() {
    for text in [
        // Backquoted, the common shape.
        "Run `wc -l data.csv` and report its output verbatim.",
        // After `command:`, to the end of the line — the operator's own shape.
        "Run exactly this Bash command and nothing else, then report its output verbatim: \
         wc -l data.csv",
        // A read operand of a command that is not obviously a writer.
        "Run `grep -c TODO src.rs` and report its output verbatim.",
    ] {
        assert_eq!(
            files(text),
            Vec::<String>::new(),
            "#1000: {text:?} orders a command and names no result"
        );
    }
}

/// A BACKQUOTED NAME is not a command: the commonest real deliverable is spelled in backquotes
/// too, so taking every span cleared it. A span is a command only on an explicit order to run it,
/// or with more than one word whose first is not itself a file name.
#[test]
fn a_backquoted_name_is_not_a_command_but_a_backquoted_command_is() {
    // Names — stayed demanded, one word, never a command however quoted.
    for (text, path) in [
        ("Write the result to `out.json`", "out.json"),
        ("create `src/a.py`", "src/a.py"),
        ("Run `cat a.txt` and put the result in `out.txt`", "out.txt"),
    ] {
        assert_eq!(
            files(text),
            vec![path.to_string()],
            "#1000: {text:?} names {path:?} in backquotes; one word is a name"
        );
    }
    // Two names in one sentence.
    assert_eq!(
        files("Save it as `/app/result.txt` and `/app/log.csv`"),
        vec!["/app/result.txt".to_string(), "/app/log.csv".to_string()],
        "#1000: both named paths stay demanded"
    );
    // A whole command in backquotes demands nothing.
    assert_eq!(
        files("run `python3 gen.py`"),
        Vec::<String>::new(),
        "#1000: the run writes nothing itself and names no result"
    );
    // What such a command WRITES is still a result.
    assert_eq!(
        files("`cat a.txt > b.txt`"),
        vec!["b.txt".to_string()],
        "#1000: the command itself writes b.txt"
    );
}

/// The two escapes the rule owes, so it cannot clear a file the run really must produce.
#[test]
fn a_command_written_or_elsewhere_named_file_stays_a_deliverable() {
    // (a) The command itself writes the file — `>`, `-o`, `tee`.
    for (text, path) in [
        (
            "Run `cat a.txt b.txt > all.txt` and report nothing.",
            "all.txt",
        ),
        (
            "Run `curl -s -o page.html https://example.com` and report nothing.",
            "page.html",
        ),
        (
            "Run `ls -1 | tee listing.txt` and report its output.",
            "listing.txt",
        ),
    ] {
        assert_eq!(
            files(text),
            vec![path.to_string()],
            "#1000: {text:?} writes {path:?} itself, so {path:?} is a result"
        );
    }
    // (b) Named again, outside the command, as a result.
    let named = "Run this command and nothing else: `wc -c data.csv`. Then put the count in \
                 data.csv";
    assert!(
        files(named).iter().any(|path| path == "data.csv"),
        "#1000: {named:?} names data.csv again as a result"
    );
}

/// The replay over requests that really happened on this machine.
///
/// Ignored, because the corpus is not in the tree: it is the first user message of every print-mode
/// (`-p`) session recorded here, collected out of `~/.jack/projects`. Point `JACK_1000_CORPUS` at
/// the collected JSON (an array of `{"file": …, "text": …}`) and `JACK_1000_OUT` at where the
/// per-request demands should be dumped; then run with `--ignored` against both arms, with the same
/// corpus, and diff the two counts. Only counts and invented examples belong in the PR.
///
/// It asserts nothing about the corpus itself — the requests are whatever happened — so the same
/// row runs on the unfixed arm and the fixed one.
#[test]
#[ignore = "needs JACK_1000_CORPUS pointed at the collected print-mode requests"]
fn replay_the_printed_requests_recorded_on_this_machine() {
    let Ok(corpus_path) = std::env::var(CORPUS_ENV) else {
        eprintln!("{CORPUS_ENV} unset — nothing to replay");
        return;
    };
    let raw = std::fs::read_to_string(&corpus_path).expect("read the corpus");
    let requests = json_requests(&raw);
    assert!(
        !requests.is_empty(),
        "the corpus at {corpus_path} held no request text"
    );

    // index -> the paths the REAL extractor demands of that request.
    let mut out = String::from("{\n");
    let mut total = 0usize;
    let mut with_any = 0usize;
    let mut options = 0usize;
    for (index, text) in requests.iter().enumerate() {
        let got = files(text);
        total += got.len();
        if !got.is_empty() {
            with_any += 1;
        }
        // An option word: the demand is a dash word, the defect's own shape.
        options += got
            .iter()
            .filter(|path| {
                path.rsplit('/')
                    .next()
                    .is_some_and(|base| base.starts_with('-'))
            })
            .count();
        let rendered: Vec<String> = got.iter().map(|path| format!("{path:?}")).collect();
        out.push_str(&format!("  \"{index}\": [{}],\n", rendered.join(", ")));
    }
    out.push_str("}\n");
    if let Ok(dest) = std::env::var(OUT_ENV) {
        std::fs::write(&dest, &out).expect("write the demand dump");
    }

    eprintln!(
        "REPLAY requests={} with_any_demand={with_any} demands={total} option_words_demanded={options}",
        requests.len()
    );
    for text in requests.iter() {
        for path in files(text) {
            if path
                .rsplit('/')
                .next()
                .is_some_and(|base| base.starts_with('-'))
                && options <= 8
            {
                eprintln!("  OPTION {path:?} <- {:?}", text.replace('\n', " "));
            }
        }
    }
}

/// The `text` fields of the corpus JSON, in order.
///
/// Hand-rolled rather than through `serde_json` so the row needs no dev-dependency the crate does
/// not already carry for its own tests.
fn json_requests(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(at) = rest.find("\"text\"") {
        rest = &rest[at + "\"text\"".len()..];
        let Some(open) = rest.find('"') else { break };
        rest = &rest[open + 1..];
        let mut text = String::new();
        let mut chars = rest.char_indices();
        let mut consumed = 0usize;
        while let Some((at, ch)) = chars.next() {
            match ch {
                '\\' => {
                    let Some((_, next)) = chars.next() else { break };
                    text.push(match next {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                    consumed = at + next.len_utf8();
                }
                '"' => {
                    consumed = at + 1;
                    break;
                }
                other => {
                    text.push(other);
                    consumed = at + other.len_utf8();
                }
            }
        }
        rest = &rest[consumed..];
        if !text.trim().is_empty() {
            out.push(text);
        }
    }
    out
}
