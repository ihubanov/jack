//! #299 gap 1 — the release workflow's MAIN arm publishes a NORMAL, `latest` release.
//!
//! The client fetches `${repo}/releases/latest/download/jack-update.json` (built by
//! `manifest_url()` in `crates/jack-cli/src/update.rs` from the build-time `JACK_RELEASE_REPO`).
//! GitHub's `releases/latest` endpoint skips prereleases, so a rolling `main` release created with
//! `--prerelease` is invisible to every installed client: the download returns 404 and unattended
//! self-update cannot work, however healthy the assets are.
//!
//! These assertions read the REAL `.github/workflows/release.yml` (relative to
//! `CARGO_MANIFEST_DIR`) rather than a fixture copy: a copy would stay green while the workflow
//! regressed. The workflow is YAML plus shell, not a compiled library, so this is a source-level
//! pin; the live `curl -sL .../releases/latest/download/jack-update.json` check happens on the
//! GitHub Actions run after merge.

use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn release_workflow() -> String {
    let path = repo_root().join(".github/workflows/release.yml");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn update_source() -> String {
    let path = repo_root().join("crates/jack-cli/src/update.rs");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The `run: |` script of the workflow step named `step_name`.
fn step_script(workflow: &str, step_name: &str) -> String {
    let lines: Vec<&str> = workflow.lines().collect();
    let marker = format!("- name: {step_name}");
    let name_idx = lines
        .iter()
        .position(|l| l.contains(&marker))
        .unwrap_or_else(|| panic!("step '{step_name}' not found in release.yml"));
    let run_rel = lines[name_idx..]
        .iter()
        .position(|l| l.trim() == "run: |")
        .unwrap_or_else(|| panic!("step '{step_name}' has no block `run: |` script"));
    let run_idx = name_idx + run_rel;
    let indent = lines[run_idx].len() - lines[run_idx].trim_start().len();
    let mut script = String::new();
    for line in &lines[run_idx + 1..] {
        if line.trim().is_empty() {
            script.push('\n');
            continue;
        }
        let line_indent = line.len() - line.trim_start().len();
        if line_indent <= indent {
            break;
        }
        script.push_str(line);
        script.push('\n');
    }
    script
}

/// One shell command starting at `needle`, including `\`-continued lines.
fn shell_command<'a>(script: &'a str, needle: &str) -> &'a str {
    let start = script
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` is missing from the publish script"));
    let rest = &script[start..];
    let mut end = rest.find('\n').unwrap_or(rest.len());
    loop {
        if !rest[..end].trim_end().ends_with('\\') {
            break;
        }
        let next = end + 1;
        match rest[next..].find('\n') {
            Some(off) => end = next + off,
            None => {
                end = rest.len();
                break;
            }
        }
    }
    &rest[..end]
}

const PUBLISH_STEP: &str =
    "create the release if absent, then attach every tarball WITH its checksum";

/// The MAIN section of the publish step: from `tag="main"` up to the upload command.
fn main_section(publish: &str) -> &str {
    let start = publish
        .find("tag=\"main\"")
        .expect("the publish step must have a MAIN arm assigning tag=\"main\"");
    let rest = &publish[start..];
    let end = rest
        .find("gh release upload \"$tag\"")
        .expect("the publish step must upload the assets after the MAIN arm");
    &rest[..end]
}

/// The MAIN arm must create a NON-prerelease release and mark it `latest`.
///
/// `--prerelease` is what makes `releases/latest/download/jack-update.json` 404 for every client,
/// so its presence on the create command is a hard failure. `--latest` is required so the rolling
/// release wins the `latest` pointer over any tag release.
#[test]
fn the_main_arm_creates_a_normal_latest_release() {
    let workflow = release_workflow();
    let publish = step_script(&workflow, PUBLISH_STEP);
    let main = main_section(&publish);

    let create = shell_command(main, "gh release create");
    let tokens: Vec<&str> = create.split_whitespace().collect();
    assert!(
        !tokens
            .iter()
            .any(|tok| *tok == "--prerelease" || tok.starts_with("--prerelease=") || *tok == "-p"),
        "the MAIN arm must NOT create the rolling release as a prerelease — \
         releases/latest skips prereleases, so jack-update.json would 404. Command: {create}"
    );
    assert!(
        tokens.contains(&"--latest"),
        "the MAIN arm must pass --latest when creating the rolling release. Command: {create}"
    );
}

/// An existing rolling `main` release was created as a prerelease by the old workflow, and
/// `gh release upload --clobber` only replaces assets — it never changes `isPrerelease` or the
/// `latest` pointer. The publish step must explicitly convert it and re-assert `latest`.
#[test]
fn the_publish_step_converts_an_existing_prerelease_release_to_latest() {
    let workflow = release_workflow();
    let publish = step_script(&workflow, PUBLISH_STEP);

    let edit = shell_command(&publish, "gh release edit \"$tag\"");
    let tokens: Vec<&str> = edit.split_whitespace().collect();
    assert!(
        tokens
            .iter()
            .any(|tok| *tok == "--prerelease=false" || *tok == "--prerelease=0"),
        "an existing rolling release created as a prerelease must be converted off prerelease \
         on every run. Command: {edit}"
    );
    assert!(
        tokens.contains(&"--latest"),
        "the conversion must also re-assert the latest pointer. Command: {edit}"
    );
    assert!(
        publish.find("gh release edit \"$tag\"") < publish.find("gh release upload \"$tag\""),
        "the prerelease conversion must run before the asset upload so the release is normal by \
         the time the assets land"
    );
}

/// The read-back must FAIL the job when the release is a prerelease or when `releases/latest`
/// resolves to some other release — printing the flags is not an assertion.
#[test]
fn the_read_back_asserts_not_prerelease_and_resolves_latest() {
    let workflow = release_workflow();
    let publish = step_script(&workflow, PUBLISH_STEP);
    let upload_at = publish
        .find("gh release upload \"$tag\"")
        .expect("the publish step must upload assets");
    let readback = &publish[upload_at..];

    assert!(
        readback.contains("--json isPrerelease --jq '.isPrerelease'"),
        "the read-back must read isPrerelease into a value it can judge: {readback}"
    );
    assert!(
        readback.contains("[ \"$prerelease\" != \"false\" ]") && readback.contains("exit 1"),
        "the read-back must FAIL when the release is a prerelease: {readback}"
    );
    assert!(
        readback.contains("releases/latest"),
        "the read-back must resolve the repository's latest release through /releases/latest: \
         {readback}"
    );
    assert!(
        readback.contains("[ \"$latest_tag\" != \"$tag\" ]") && readback.contains("exit 1"),
        "the read-back must FAIL when releases/latest does not resolve to this release: {readback}"
    );
}

/// The workflow's uploaded manifest asset must be the exact file the client's `manifest_url()`
/// requests from `releases/latest/download/`, in the repo the build bakes in.
#[test]
fn the_uploaded_manifest_asset_matches_the_client_update_url() {
    let workflow = release_workflow();
    let publish = step_script(&workflow, PUBLISH_STEP);
    let upload = shell_command(&publish, "gh release upload \"$tag\"");
    let uploaded_manifest = upload
        .split_whitespace()
        .find_map(|tok| {
            tok.strip_prefix("dist/")
                .filter(|rest| *rest == "jack-update.json")
        })
        .expect("the publish step must upload dist/jack-update.json");
    assert_eq!(uploaded_manifest, "jack-update.json");
    let uploaded_sig = upload
        .split_whitespace()
        .find_map(|tok| {
            tok.strip_prefix("dist/")
                .filter(|rest| *rest == "jack-update.json.minisig")
        })
        .expect("the manifest's .minisig sibling must be uploaded beside it");
    assert_eq!(uploaded_sig, "jack-update.json.minisig");

    // The three build jobs bake JACK_RELEASE_REPO from github.repository, so the repo the client
    // composes its URL for is the same repo this workflow publishes the release in.
    let baked = workflow
        .matches("JACK_RELEASE_REPO: ${{ github.repository }}")
        .count();
    assert_eq!(
        baked, 3,
        "all three platform builds must bake JACK_RELEASE_REPO from github.repository"
    );

    // Read the template the client actually composes. Its literal must be the
    // releases/latest/download/<asset> form, and for a configured repo it must produce exactly
    // https://github.com/<repo>/releases/latest/download/jack-update.json.
    let source = update_source();
    let template = source
        .lines()
        .find_map(|line| {
            let start = line.find("\"https://github.com/")?;
            let rest = &line[start + 1..];
            let end = rest.find('"')?;
            let literal = &rest[..end];
            literal
                .contains("/releases/latest/download/jack-update.json")
                .then(|| literal.to_owned())
        })
        .expect(
            "update.rs must compose the client URL from releases/latest/download/jack-update.json",
        );
    assert!(
        template.contains("{repo}/releases/latest/download/"),
        "the client URL must be parameterised by the configured repo: {template}"
    );
    let composed = template.replace("{repo}", "acme/jack");
    assert_eq!(
        composed,
        format!("https://github.com/acme/jack/releases/latest/download/{uploaded_manifest}"),
        "a configured build must compose exactly the releases/latest/download/<manifest> URL"
    );
}
