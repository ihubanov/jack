# Recommended settings: a fully wired Jack

A fresh install runs with conservative defaults: most of Jack's newer features ship **off**
until each has proven itself on its own. This page is the configuration the maintainers use
every day. It switches on memory (SAGE) with semantic recall, the background companion, the
verification and anti-loop checks, and the tool-use helpers.

It works the same on Linux, macOS and Windows (WSL2) — start a new Jack session after installing
it.

## Install it as a profile

The feature switches below ship as a bundled profile, so you do not have to copy this page:

```bash
jack config profile full      # installs the switches into features.env and starts naming it
jack config profile           # reports the active profile and where it lives
jack vitals                   # `settings-profile` lists every switch that disagrees with it
```

`install.sh --profile full` runs the same step for you, so a fresh install can arrive already
configured. `features.env` is sourced from your login profile and holds only the switches; your
own `env` file still holds the endpoints, so re-running the command never overwrites them.

The profile is generated from [feature-switches.md](feature-switches.md)'s curation rather than
hand-maintained, so the switches it sets and the values on this page cannot drift apart.

The **endpoints** in section 1 are the exception. They are host-specific — a URL, a model id, a
vector width — so no shipped profile can carry them and you set them yourself.

Every switch below is listed, with its status, in [feature-switches.md](feature-switches.md).
Most are marked *experimental*: they are used daily, but have not yet earned a place in the
defaults. Any line can be removed to go back to the default.

## 1. Endpoints

Jack runs no language model locally in this setup. Point it at an OpenAI-compatible endpoint:

```bash
export JACK_BASE_URL=https://<model-endpoint>          # OpenAI-compatible base URL
export JACK_MODEL=<model-id>
# export JACK_API_KEY=<key>                             # only if your endpoint needs one
```

Embeddings give memory semantic recall (without them, recall is keyword-only). They are used by
Jack and by its memory node:

```bash
export JACK_EMBED_URL=https://<embeddings-endpoint>/v1/embeddings
export JACK_EMBED_MODEL=<embedding-model-id>
export SAGE_EMBEDDING_PROVIDER=openai-compatible
export SAGE_EMBEDDING_BASE_URL=https://<embeddings-endpoint>
export SAGE_EMBEDDING_MODEL=<embedding-model-id>
export SAGE_EMBEDDING_DIMENSION=<vector-size>           # must match the model, e.g. 1024 or 1536
```

Reranking (optional) re-orders recalled memories with a TEI-compatible endpoint:

```bash
export JACK_RERANK_URL=https://<rerank-endpoint>        # base URL only
export JACK_RERANK_KIND=tei
export JACK_RERANK_MODEL=<rerank-model-id>
# or, for no reranking:  export SAGE_RERANK_ENABLED=0
```

## 2. Memory judge

The memory judge decides which memories are worth keeping. Its verdict comes from your main model
endpoint. On a machine **without a suitable GPU**, also turn the local judge off, so no judge
model runs on the CPU:

```bash
export JACK_GATE_LOCAL_JUDGE=off
```

On macOS the local judge is not bundled at all; there, use `export JACK_SAGE_MEMORY_GATE=off`
instead (see [install-macos.md](install-macos.md)).

## 3. Features

```bash
# Memory and recall
export JACK_TRANSCRIPT_DENSE=1            # semantic search over past conversations
export JACK_MEMORY_PREFETCH=1             # fetch likely-needed memories ahead of the turn
export JACK_MEMORY_HOTSET=1               # keep frequently used memories close
export JACK_SAGE_EVIDENCE=1               # memories carry their evidence
export JACK_SAGE_RECALL_DEDUPE=1          # no duplicate memories in one recall
export JACK_SAGE_OUTCOME_RANKING=1        # rank memories by how well they worked
export JACK_SAGE_REPLACES=1               # a corrected memory replaces the old one
export JACK_SELF_CORRECTIONS=1            # corrections you make are remembered
export JACK_DYN_MEM_CUELESS_BOUND=1       # long sessions stay within the model window

# Background companion
export JACK_COMPANION=1
export JACK_COMPANION_MEMORY=1
export JACK_COMPANION_STEER=1
export JACK_COMPANION_INTERRUPT=1

# Verification: finish the job, and finish it right
export JACK_VERIFY_DONE_CHECK=1           # check the task is really done before stopping
export JACK_DELIVERABLE_CHECK=1           # check stated deliverables exist
export JACK_VERIFY_GOAL_KINDS=1           # judge each goal by its kind
export JACK_VERIFY_STOP_GATE_RELAY=1
export JACK_VERIFY_REFUSAL_EVIDENCE=1
export JACK_VERIFY_SKIP_VERIFIED=1        # do not re-check what is already proven
export JACK_VERIFY_MAX_REFUSALS=5         # room to fix before giving up
export JACK_EVIDENCE_TAG=1                # flag unmeasured figures in reports

# Loops, repeats and stalls
export JACK_REPEAT_NUDGE=1                # notice repeated identical calls
export JACK_REPEAT_SHRINK=1               # serve a repeated read-only command from memory
export JACK_POLL_NUDGE=1
export JACK_POLL_BACKOFF=1                # wait inside a repeated poll instead of spinning
export JACK_STAGNATION=1                  # steer a run that stops making progress

# Tools and the working directory
export JACK_BASH_OBSERVE=1
export JACK_MISSING_TOOL_HINT=1           # suggest the right tool when one is missing
export JACK_CWD_SNAPSHOT=1
export JACK_CWD_JUDGE=1
export JACK_ROUTE_ENFORCE=1
export JACK_WEBSEARCH_HUNCH_PICK=1        # pick the best web search result
export JACK_TOOL_DESC_CAP=800             # shorter tool descriptions per request

# Model behaviour and cost
export JACK_THINK_POLICY=budget           # capped thinking on routine steps
export JACK_MAX_OUTPUT_TOKENS=28672       # stop runaway replies
export JACK_CAP_ESCAPE=1                  # a budget never ends the job; escalate instead
export JACK_LANGUAGE_DRIFT_REDO=1         # re-ask once when a reply switches language
export JACK_DIRECTIVE_NAME_MAP=1

# Sessions
export JACK_SESSION_SETUP_OVERLAP=1       # faster session start
export JACK_TAKEOVER_AGENTIC=1            # smarter import of another tool's agents and skills
export JACK_SELF_HEAL=1
```

## 4. Check it

Open a Jack session, and in a second terminal run `jack vitals`. With the endpoints above you
should see `node-reachable PASS`, `embedder-dim PASS` and `gate-verdict-source PASS`. A
`transcript-vectors` warning on a new install is normal; it clears as you use Jack.
