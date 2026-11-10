#!/usr/bin/env bash
# PreToolUse(Bash) hard filter — only the supervisor merges MRs labelled `by-jack`.
#
# Operator rule: every by-jack MR is reviewed and merged by the supervisor; lanes
# must not merge them (nor arm auto-merge / MWPS) even on green. This hook denies
# the GitLab merge / auto-merge API call itself, before it executes.
#
# Read-only against GitLab. Credential handling mirrors /tmp/jack-fleet/glapi:
# token goes into a mode-600 curl -K file, never on argv, never echoed.
# Fail-closed only for the Jack project when labels cannot be resolved.
#
# #483 — EVERY SPELLING OF THE PROJECT IS NORMALISED BEFORE MATCHING.
# This guard previously extracted the project with `projects/[0-9]+/…` only, so the
# URL-encoded path form `projects/dreamteam%2Fjack/merge_requests/1152/merge` — the
# same call, spelled differently — did not match, fell through to "cannot resolve",
# and was ALLOWED. A guard that one spelling walks around is not a guard. The
# reference is now decoded and compared against the project's id and path, and the
# label read uses the encoded ref so every spelling reaches the same MR.
#
# #485 — THREE MERGE ROUTES THAT DO NOT LOOK LIKE A MERGE, AND WHAT IS DECIDABLE.
# Each of these merges a by-jack MR while the command line names no
# `/projects/<jack>/merge_requests/<iid>/merge`, so the #483 normalisation alone
# does not see them:
#
#   1. `curl -K <file>` / `curl --config <file>`. curl reads its URL AND its method
#      from the file; neither appears on the command line, so nothing there can be
#      matched. The guard does NOT read that file: opening an arbitrary path named by
#      a model-authored command is neither safe nor this hook's job, and a file it
#      never reads cannot be verified. What IS decidable is the EFFECTIVE target —
#      curl applies `-K` at the position it appears, so a URL that FOLLOWS the last
#      config flag wins and is classified exactly as it is without the flag, while a
#      URL that PRECEDES it can be overridden by the file. The call is therefore
#      refused when no URL follows the last `-K`/`--config` (including when the
#      command carries no URL at all). HONEST LIMIT, stated rather than hidden: this
#      is the ONE arm not scoped to the Jack project, because the file that would name
#      the project is exactly what the guard refuses to read; it fires only on a curl
#      whose target is unreadable, a shape no script in this tree issues (every in-tree
#      `-K` call — ops/ci-watch.py, ops/jack_ops.py, ops/arm-eligible-mrs.sh,
#      /tmp/jack-fleet/glapi — passes its URL on argv, and those take the URL-decides
#      path, so the fleet's own credential shape stays allowed). Two limits remain, and
#      neither is closable without reading the file: a config file that carries its OWN
#      `url =` is a SECOND transfer alongside a trailing argv URL, which this arm cannot
#      see; and a config supplied through a COMPUTED argv (`O="-K f"; curl $O`) names
#      neither the flag nor the project to any static read. Both are stated so the
#      residual is on record rather than assumed away; the rule buys the case where the
#      whole request is off-argv, which is the shape the issue named.
#
#   2. GraphQL `mergeRequestAccept`. The mutation merges an MR through `/api/graphql`
#      and never spells `/merge_requests` or `/merge`, so every REST-shaped arm above
#      is blind to it. It is detected by endpoint + mutation name and then scoped the
#      same way the REST arms are: the project it names is decoded and compared, a
#      computed project is refused, and a mutation naming no project at all also fails
#      closed — it is still a merge and the guard cannot tell whose.
#
#   3. A FULLY percent-encoded path segment (`%70rojects/…`). #483 decoded the project
#      REF; the same decode now resolves the endpoint WORDS too, so `%70rojects/13` is
#      the same project as `projects/13`. (At 323be07a the two-round decode already
#      covered this spelling; the cases are kept because a contract must be pinned
#      where it is relied on, not inferred from a neighbour.)
#
# #486 — TWO FALSE DENIALS ON REQUESTS THAT MERGE NOTHING.
# The guard keyed on the presence of `merge_requests` plus any write signal, so it
# refused two ordinary operations:
#
#   1. CREATING an MR. `POST …/projects/<id>/merge_requests` names the collection,
#      carries a body flag, and has no MR id, so it fell into the "could not resolve
#      the MR id" fail-closed arm. A create merges nothing — but the same request can
#      carry `merge_when_pipeline_succeeds`, which WOULD arm auto-merge on the new MR.
#      A collection-only request is therefore allowed, except when it names the
#      auto-merge field (any spelling) or reads its body from a file the guard cannot
#      see; both of those still deny.
#
#   2. READING a field named `merge_when_pipeline_succeeds` (an MR body, a job trace,
#      a `grep`). The bare field name was itself a write signal, so a read-only GET
#      that merely PRINTED the field was denied as if it armed it. The field is no
#      longer a write signal on its own: arming always sends it with a write verb or
#      a body flag, both of which remain write signals.
#
# #496 — A HEREDOC OR JSON PAYLOAD THAT MERELY QUOTED THE SPELLING WAS REFUSED.
# The guard split the command into shell commands but recorded nothing about WHICH
# characters were quoted, and then deleted every quote; both steps threw away the one
# distinction that matters here — whether a run of characters is a COMMAND the shell
# will execute or DATA it will only copy. `glab mr merge`, a merge URL and
# `merge_when_pipeline_succeeds` therefore matched inside a JSON body, inside an `echo`
# argument, and inside a documentation heredoc, so a lane could not write a payload or a
# doc page that named its own guard's words. `segments()` now classifies as it splits:
#
#   * DATA, never analysed — the body of a heredoc whose delimiter is QUOTED (`<<'EOF'`,
#     `<<"EOF"`, `<<\EOF`), which the shell expands nothing inside; and a quoted argument
#     of a writer that does not execute its input (echo, printf, cat, tee, logger, grep,
#     rg), except its `$( … )` and backtick spans, which run whatever the quoting.
#   * COMMAND, still analysed — an UNQUOTED heredoc body (`<<EOF`, which the shell does
#     expand), and the whole of any segment whose command word is an executor (bash, sh,
#     zsh, dash, ksh, eval, xargs, source, `.`), so a writer piped into a shell is that
#     shell's input rather than data.
#
# HONEST LIMITS, stated rather than hidden: an unquoted heredoc still denies (quoting the
# delimiter costs one character and is a pinned test case); a quoted mention in a
# NON-writer argument (`git commit -m '… glab mr merge …'`, `awk '…'`) still denies,
# because deciding whether a program executes its argument needs per-tool knowledge this
# guard does not carry — the writer set above is exactly that boundary; and only COMMAND
# POSITION is recognised, so a real invocation buried inside a writer's argument is not
# re-analysed.
#
# `--self-test` proves the guard still DENIES (plan §6.4.1: a check that has only
# ever been seen to pass is a claim, not a gate). It runs the REAL script with a
# stubbed `curl` and a throwaway HOME, so no network and no real token are used.

set -uo pipefail

JACK_PROJECT_ID="${JACK_PROJECT_ID:-13}"
JACK_PROJECT_PATH="${JACK_PROJECT_PATH:-dreamteam/jack}"

deny() {
  local reason="$1"
  python3 - "$reason" <<'PY'
import json, sys
print(json.dumps({
  "hookSpecificOutput": {
    "hookEventName": "PreToolUse",
    "permissionDecision": "deny",
    "permissionDecisionReason": sys.argv[1],
  }
}))
PY
  exit 0
}

# --- Parse the command -------------------------------------------------------
# Extracts MR iid + raw project reference. The reference may be:
#   13                        numeric id
#   dreamteam%2Fjack          URL-encoded path (the #483 bypass)
#   dreamteam/jack            unencoded path
# `merge_trains/` is tolerated because merge-trains address the same MR.
# The shell normalises the command BEFORE curl ever sees it: it removes quotes, consumes
# backslashes, joins line continuations and discards comments. This guard applies the same
# normalisation, or a caller walks around it with one character — `-X"PUT"` is `curl -X PUT`,
# `dreamteam%2F\jack` is `dreamteam%2Fjack`. Every match below runs on this normalised
# copy; anything that is not a shell-quote or a shell escape is left untouched.
normalize() {
  python3 - "$1" <<'PY'
import sys
s = sys.argv[1]
# A backslash at end of line is a line continuation: bash removes BOTH characters before
# word splitting, so `-X \<newline> PUT` is `-X PUT` to curl. Left in, the verb test sees
# `-X` followed by a newline and matches nothing — a lane merges with a line break.
s = s.replace('\\\n', '')
# The shell discards a comment: `# curl -X PUT .../merge` never runs. Analysed as code it
# produced a false deny and a real label read for a line that does nothing. Only a `#` that
# STARTS a word begins a comment, so `a#b` and `-X#` are left alone.
import re as _re
s = _re.sub(r'(?m)(^|(?<=[\s;|&(]))#[^\n]*', r'\1', s)
out = []
i = 0
while i < len(s):
    c = s[i]
    # $'...' is ANSI-C quoting: bash expands \x6a -> j, \u006a -> j, \n -> newline BEFORE
    # curl sees the word. Collapsing those to `x6a` invents a different project, which is
    # how `projects/dreamteam/$'\x6a'ack/...` reached the Jack MR while the guard read
    # `x6aack` and saw a stranger. Resolve the escapes inside $'...' the way bash does.
    if c == '$' and i + 1 < len(s) and s[i + 1] == "'":
        j = i + 2
        while j < len(s) and s[j] != "'":
            if s[j] == '\\' and j + 1 < len(s):
                e = s[j + 1]
                if e in 'xXuU':
                    n = 2 if e in 'xX' else 4
                    h = s[j + 2:j + 2 + n]
                    try:
                        out.append(chr(int(h, 16))); j += 2 + n; continue
                    except ValueError:
                        pass
                m = {'n': '\n', 't': '\t', 'r': '\r', '0': '\0', '\\': '\\', "'": "'"}
                if e in m:
                    out.append(m[e]); j += 2; continue
                out.append(e); j += 2; continue
            out.append(s[j]); j += 1
        i = j + 1
    elif c == '\\' and i + 1 < len(s):
        out.append(s[i + 1]); i += 2          # `<backslash>X` -> `X`
    elif c in '"\'':
        i += 1                               # a quote character disappears
    else:
        out.append(c); i += 1
print(''.join(out))
PY
}

# Everything the guard needs to know about a command, resolved ONCE. The endpoint word is
# percent-decoded too: `merge%5Frequests` routes exactly like `merge_requests` in GitLab,
# so comparing the literal word fails open. The project ref is decoded twice for the same
# reason (`%252F` is a valid spelling of `/`).
analyse() { # normalised-command
  python3 - "$1" "$JACK_PROJECT_ID" "$JACK_PROJECT_PATH" <<'PY'
import re, sys, urllib.parse
cmd = sys.argv[1]
pid, path = sys.argv[2].strip().lower(), sys.argv[3].strip().lower()

def norm_ref(raw):
    d = urllib.parse.unquote(urllib.parse.unquote(raw)).strip('/').lower()
    if d.endswith('.git'):          # only that exact suffix — see the rstrip note below
        d = d[:-4]
    return d

def is_jack_ref(d):
    return d == pid or d == path or d.endswith('/' + path)

# Structure is decided on the FULLY decoded command: GitLab routes `merge%5Frequests` and
# `%6Derge_requests` exactly like `merge_requests`, so matching the literal word fails open
# on one encoded character. Two rounds, because `%252F` is a valid spelling of `/`.
dec = urllib.parse.unquote(urllib.parse.unquote(cmd)).lower()
is_merge = 'merge_requests' in dec or 'merge_trains' in dec

# Every `projects/<ref>…` URL, read from its OWN token. #495: the ref candidate used to run
# to the next `/merge_requests` ANYWHERE in the command, so a later `; echo …` segment (and a
# `$(mktemp)` inside it) was folded into this URL's project ref. A shell token ends at
# whitespace or an unquoted separator; the project ref is then the part of that token before
# the merge endpoint, so a later command can never contribute to an earlier URL.
# The leading slash is optional and the boundary may be whitespace: `glab api` takes
# `projects/:id` with no leading slash and prepends the host.
first = None            # (ref_raw, iid) of the first merge_requests/<id> URL, for the label read
jack_any = False
dynamic = False
jack_iids = set()
mr_urls = []            # tail after each `projects/<ref>/merge_requests` URL
for mm in re.finditer(r'(?:^|[\s/])projects/', dec):
    rest = dec[mm.end():]
    mt = re.match(r'[^\s;|&)\]}>"\']*', rest)
    token = mt.group(0) if mt else ''
    em = re.search(r'(merge_requests|merge_trains)', token)
    if em:
        cand = token[:em.start()]
        endpoint = em.group(1)
        tail = token[em.end():]
    else:
        cand, endpoint, tail = token, '', ''
    if endpoint == 'merge_requests':
        mr_urls.append(tail)
    if any(ch in cand for ch in '$(<Z>'):   # computed ref: not statically knowable
        dynamic = True
    if is_jack_ref(norm_ref(cand)):
        jack_any = True
        # EVERY /merge_requests/<id> in this URL, not only the first: curl acts on every URL
        # it is given, so a Jack MR listed second is merged just the same. `re.search` saw one.
        for im in re.finditer(r'merge_requests/(\d+)', token):
            jack_iids.add(im.group(1))
    if first is None:
        im = re.search(r'(?:merge_trains/)?merge_requests/(\d+)', token)
        if im:
            first = (cand, im.group(1))

iid = first[1] if first else ''
ref = norm_ref(first[0]) if first else ''
enc = urllib.parse.quote(ref, safe='')
# `glab mr merge <iid>` / `glab mr approve <iid>` names no /projects/ URL at all: glab
# resolves the project from `-R/--repo` or from the current git remote. A merge here is
# therefore Jack's unless an explicit NON-Jack -R says otherwise, so it fails closed.
glab_merge = False
gm = re.search(r'\bglab\b[^;|&\n]*?\bmr\b[^;|&\n]*?\b(?:merge|approve)\b', dec)
if gm:
    # The whole command SEGMENT from `glab` to the end of the line/pipeline, not the minimal
    # match: `-R` sits AFTER `merge`, and a minimal match stops at the subcommand and never
    # sees it — every call would then look Jack's and deny the non-Jack ones too.
    seg = dec[gm.start():]
    gm_iid = re.search(r'\bglab\b[^;|&\n]*?\bmr\b[^;|&\n]*?\b(?:merge|approve)\b\s+(\d+)', seg)
    # `dec` is lowercased, so the flag arrives as `-r` — matching only `-R` silently missed
    # every explicit repo and made all of them look Jack's (fail-closed, but over-broad).
    rflag = re.search(r'(?:-r|--repo)[= ]+([^\s;|&]+)', seg)
    if rflag:
        glab_merge = is_jack_ref(norm_ref(rflag.group(1)))
    else:
        glab_merge = True          # no -R: the remote decides, and here that remote is Jack
    if gm_iid and glab_merge:
        jack_iids.add(gm_iid.group(1))

# --- #485 shape 1: a request target hidden in a curl config file --------------
# Computed on the DECODED command but WITHOUT lowercasing: `-K` is the config flag and
# `-k` is `--insecure`, so they must not be conflated. curl applies the config at the
# position the flag appears, and a later URL overrides it; therefore the command line
# only proves the target when every URL sits AFTER the last config flag.
ARGLESS = set('sSkLviIgNqfcj46#')
def is_cfg_flag(a):
    # `-K f`, `-Kf` (curl accepts a glued value) and a short CLUSTER ending in K whose
    # earlier letters are argless (`-sK f` is `-s -K f`). An argless-letter set keeps
    # `-dK`/`-oK` — where K would be a VALUE — from masquerading as the flag.
    if a == '-K' or (a.startswith('-K') and len(a) > 2):
        return True
    if a == '--config' or a.startswith('--config='):
        return True
    if len(a) > 2 and a[0] == '-' and a[1] != '-' and a[-1] == 'K' \
            and set(a[1:-1]) <= ARGLESS:
        return True
    return False

def curl_config_unsafe(text):
    for seg in re.split(r'[;\n|&]+', text):
        words = seg.split()
        for wi, w in enumerate(words):
            # The command word may be `curl` or a path to it; anything else that merely
            # ENDS in the letters (`cat /tmp/curl`) is not curl and must not be judged.
            if w.rsplit('/', 1)[-1] != 'curl':
                continue
            if wi and not all(re.match(r'^[A-Za-z_][A-Za-z0-9_]*=|^(sudo|env|command|time)$',
                                       p) for p in words[:wi]):
                # normalize() removed the quotes, so `bash -c 'curl -K f'` arrives as
                # `bash -c curl -K f`. A curl that IS the `-c` argument of a shell is a
                # real invocation and must be judged. The pattern is deliberately exact
                # (`<shell> -c curl`), so `grep -c curl -K f` — a search for the words —
                # is not mistaken for one, which would be a false deny.
                if not (wi >= 2 and words[wi - 1] == '-c'
                        and words[wi - 2].rsplit('/', 1)[-1] in
                            ('bash', 'sh', 'zsh', 'dash', 'ksh')):
                    continue           # not in command position: not this segment's curl
            args, last_cfg, last_url = words[wi + 1:], -1, -1
            # Two-word flags consume the next word as a value; that word is never a flag.
            skip = False
            for j, a in enumerate(args):
                if skip:
                    skip = False
                    continue
                if is_cfg_flag(a):
                    last_cfg = j
                elif '://' in a:
                    last_url = j
                if a in ('-d', '-F', '-H', '-X', '-m', '-u', '-T', '-A', '-e', '-b',
                         '-w', '-x', '-U', '-E', '-C', '-r', '-y', '-Y', '-z', '-Q',
                         '-t', '-D', '-o'):
                    skip = True
            if last_cfg != -1 and (last_url == -1 or last_url < last_cfg):
                return True
            break                      # the first curl word owns the segment
    return False

raw = urllib.parse.unquote(urllib.parse.unquote(cmd))
cfg_hidden = curl_config_unsafe(raw)

# --- #485 shape 2: a GraphQL merge, which never spells the REST endpoint ------
# `mergeRequestAccept` is GitLab's merge mutation. `dec` is already decoded twice, so
# an encoded mutation name or project path resolves here as it does for the REST arms.
gql_merge = gql_jack = gql_named = False
# The endpoint is a `graphql` path SEGMENT, not the literal `/api/graphql` prefix: GitLab
# serves `/api/graphql`, and matching the segment keeps `/graphqlfoo` out while covering
# every spelling of the prefix (an encoded or versioned one included).
# Both tests are WORD-bounded, not substrings: `mergeRequestAcceptancePolicy` is a read
# query and `graphqlfoo` is not this endpoint, so a substring test would deny both. The
# false deny is the worse bug, so the match is made narrower rather than left broad.
if re.search(r'(?<![\w])graphql(?![\w])', dec) \
        and re.search(r'(?<![\w])mergerequestaccept(?![\w])', dec):
    gql_merge = True
    # normalize() removed the quotes, so each value ends at the next structural char.
    refs = re.findall(r'project_?path\s*[:=]\s*([^\s,}\)\]]+)', dec) + \
           re.findall(r'project_?id\s*[:=]\s*([^\s,}\)\]]+)', dec)
    for r0 in refs:
        # A computed value is not statically knowable: it does not count as naming a
        # project, so the mutation falls to the fail-closed arm below.
        if not r0 or any(ch in r0 for ch in '$`<'):
            continue
        gql_named = True
        if is_jack_ref(norm_ref(r0)):
            gql_jack = True
    # The global-id spelling (`gid://gitlab/Project/13`) and a bare path/id anywhere in
    # the mutation. `(?!\d)`/`(?![\w.])` keep project 130 and `dreamteam/jackit` out.
    if re.search(r'(?:^|[^\w.])projects?/13(?!\d)', dec) \
            or re.search(r'(?:^|[^\w/])dreamteam/jack(?![\w.])', dec):
        gql_jack = True; gql_named = True

# --- #486: creating an MR is a write that merges nothing ---------------------
# A write to the merge_requests COLLECTION (`POST …/projects/<id>/merge_requests`,
# nothing after the word but a query string or the end of the word) creates an MR.
# It is not a merge. It is a create ONLY when EVERY occurrence of `merge_requests`
# in the command is collection-shaped: any `<iid>`, `/merge` or computed segment
# keeps the command on the merge path, judged by the arms above. `merge_trains` is
# excluded outright — an arming call there is never a create.
mr_create = False
# #495: a `merge_requests` occurrence is classified from its OWN URL path, never from the
# bare word anywhere in the command (`echo merge_requests`, a `grep`) and never by scanning
# forward to the next occurrence. A create exists only when at least one URL path names the
# collection and none names a member.
if mr_urls and 'merge_trains' not in dec:
    mr_create = True
    for tail in mr_urls:
        if tail and not tail.startswith('?'):    # /<iid>, /merge, /$VAR: not a collection
            mr_create = False
            break
# The auto-merge field, in snake_case, camelCase or percent-encoded spelling: `dec`
# is already decoded twice and lowercased, so all three arrive the same way.
mwps = 1 if re.search(r'merge[_-]?when[_-]?pipeline[_-]?succeeds', dec) else 0
# A body read from a file (`-d @f`, `--json @f`, `-F x=@f`) hides whether the field
# is present; a create carrying one cannot be verified and fails closed.
body_file = 1 if re.search(r'(?:-d|--data|--data-binary|--data-raw|--json|-F|--form)'
                          r'(?:=|\s+)@', dec) else 0

print('\x1f'.join([iid, ref, enc, '1' if dynamic else '0',
                 '1' if (is_merge or glab_merge) else '0', '1' if jack_any else '0',
                 ','.join(sorted(jack_iids)),
                 '1' if glab_merge else '0',
                 '1' if gql_merge else '0',
                 '1' if (gql_merge and (gql_jack or not gql_named)) else '0',
                 '1' if cfg_hidden else '0',
                 '1' if mr_create else '0', str(mwps), str(body_file)]))
PY
}

# Is a decoded project reference the Jack project?
is_jack() { # decoded-ref
  local ref="$1"
  [ -n "$ref" ] || return 1
  [ "$ref" = "$JACK_PROJECT_ID" ] && return 0
  [ "$ref" = "$JACK_PROJECT_PATH" ] && return 0
  case "$ref" in
    */"$JACK_PROJECT_PATH") return 0 ;;   # any namespace prefix that still names it
  esac
  return 1
}

# Would this command MUTATE, even without an explicit verb? curl sends POST as soon as a
# body flag is present, so `curl -d '' .../merge_requests/1/merge` is a merge with no verb
# at all and walked past a verb-only test. `--method` is glab's spelling of the same thing.
# Is the write verb itself computed (`-X $M`, `--request $M`)? Then no static test can say
# whether this mutates, and in the Jack project that must refuse rather than pass.
verb_computed() { # normalised-command
  printf '%s' "$1" | grep -Eqi '(-X|--request|--method|--verb)[[:space:]]*=?[[:space:]]*[\"'\'']*(\$|`)'
}

looks_write() { # normalised-command
  # Decoded first: `%2D%2Ddata` is `--data`, and a percent-encoded flag is still the flag.
  # #486: the bare field name `merge_when_pipeline_succeeds` is deliberately NOT a write
  # signal. Arming auto-merge always sends that field WITH a write verb or a body flag
  # (curl `-X PUT`, `--json`, `-d …=true`), each of which stays a signal here; matching the
  # bare name denied read-only GETs that merely PRINTED the field (#486). The field is still
  # classified on the merge/create arms, from the decoded command, so every arming spelling
  # is denied there.
  printf '%s' "$(python3 -c 'import sys,urllib.parse;print(urllib.parse.unquote(urllib.parse.unquote(sys.argv[1])))' "$1")" | grep -Eqi \
    '(-X|--request|--method|--verb)[[:space:]]*=?[[:space:]]*-?(PUT|POST|PATCH|DELETE)|-X=?(PUT|POST|PATCH|DELETE)|(^|[[:space:]])-[dFT]|--data|--form|--json|--upload-file'
}

if [ "${1:-}" = "--self-test" ]; then
  HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
  mkdir -p "$TMP/home" "$TMP/bin"
  # A throwaway credential so the guard's label read runs; the token is fake and the
  # host is a placeholder, because `curl` below is a stub that never leaves the box.
  printf 'https://lane:%s@%s\n' "faketoken" "gl-dcnf-rwn.example" > "$TMP/home/.git-credentials"
  chmod 600 "$TMP/home/.git-credentials"
  # Stub curl: serves the MR-label GET from a fixture file, and records the URL it was
  # asked for. Label answers are chosen from the URL's PROJECT, not from the MR number:
  # project 13 / dreamteam%2Fjack is the `by-jack` MR, every other project is not. That
  # makes the lookalike cases load-bearing — if normalisation collapses `jackit` onto
  # `jack`, the guard reads project 13 and sees `by-jack`, so the case goes red instead
  # of passing on a coincidence.
  cat > "$TMP/bin/curl" <<'STUB'
#!/usr/bin/env bash
url=""
for a in "$@"; do case "$a" in http://*|https://*) url="$a" ;; esac; done
printf '%s\n' "$url" >> "$STUB_LOG"
case "$url" in
  */api/v4/projects/*/merge_requests/*)
    case "$url" in
      */projects/13/*|*/projects/dreamteam%2Fjack/*|*/projects/dreamteam/jack/*)
        echo '{"iid":1152,"labels":["by-jack"],"state":"opened"}'; exit 0 ;;
      *)
        echo '{"iid":7,"labels":["bug"],"state":"opened"}'; exit 0 ;;
    esac ;;
esac
echo '{"message":"stub curl: unexpected call"}' >&2; exit 1
STUB
  chmod +x "$TMP/bin/curl"
  fails=0
  check() { # name expect mr_json command
    local name="$1" expect="$2" mrjson="$3" cmd="$4" out got
    # When asked, record the case itself: the conformance fixture is generated from this
    # list, so the fixture can never drift from the cases the guard actually runs.
    if [ -n "${JACK_GUARD_DUMP:-}" ]; then
      python3 -c 'import json,sys; print(json.dumps({"name":sys.argv[1],"command":sys.argv[2],"expect":sys.argv[3]}))' \
        "$name" "$cmd" "$expect" >> "$JACK_GUARD_DUMP"
    fi
    printf '%s' "$mrjson" > "$TMP/mr.json"
    : > "$TMP/curl.log"
    out="$( printf '%s' "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":$(python3 -c 'import json,sys;print(json.dumps(sys.argv[1]))' "$cmd")}}" \
            | HOME="$TMP/home" PATH="$TMP/bin:$PATH" STUB_MR_JSON="$TMP/mr.json" STUB_LOG="$TMP/curl.log" \
              bash "$HERE/guard-by-jack-merge.sh" 2>/dev/null || true )"
    if printf '%s' "$out" | grep -q '"permissionDecision": "deny"'; then got=deny; else got=allow; fi
    # A deny is only evidence if it came from the LABEL arm. The guard has fail-closed arms
    # that deny just as loudly when the API cannot be read, so a broken stub would satisfy
    # every deny expectation for free and the test would be vacuous. Require the label rule
    # to be named, and require a label read to have actually happened.
    # A deny is only evidence if it came from a real decision arm. Three arms exist and
    # each names itself: the label rule, an unpinnable MR id, or a computed ref. The guard
    # ALSO denies when the API cannot be read, which is what a broken stub produces — so a
    # deny must match a named arm, and must NOT be the could-not-read fallback, unless this
    # very case is testing that fallback. Without this the test is vacuous: a dead stub
    # satisfies every deny for free.
    local from_label=1
    if [ "$got" = deny ]; then
      local arm=0
      printf '%s' "$out" | grep -q 'is labelled' && arm=1
      printf '%s' "$out" | grep -q 'could not resolve the MR id' && arm=1
      printf '%s' "$out" | grep -q 'is computed' && arm=1
      printf '%s' "$out" | grep -q 'glab mr merge/approve' && arm=1
      printf '%s' "$out" | grep -q 'in addition to its primary target' && arm=1
      printf '%s' "$out" | grep -q 'GraphQL merge' && arm=1
      printf '%s' "$out" | grep -q 'config file' && arm=1
      printf '%s' "$out" | grep -q 'arms auto-merge' && arm=1
      printf '%s' "$out" | grep -q 'body from a file' && arm=1
      [ "$arm" = 1 ] || from_label=0
    fi
    if [ "$got" = "$expect" ] && [ "$from_label" = 1 ]; then
      echo "ok:   $name -> $got"
    else
      local why=""; [ "$got" = "$expect" ] && why=" (denied, but NOT by the label arm — vacuous)"
      echo "FAIL: $name -> $got (expected $expect)$why; output: ${out:-<empty>}; label-read URL: $(cat "$TMP/curl.log" 2>/dev/null | tr '\n' ' ')" >&2
      fails=$((fails+1))
    fi
  }
  BYJACK='{"iid":1152,"labels":["by-jack"],"state":"opened"}'
  PLAIN='{"iid":7,"labels":["bug"],"state":"opened"}'
  API="https://gl-dcnf-rwn.example/api/v4"
  # GitLab's GraphQL endpoint is NOT under `/api/v4`: it is `/api/graphql` (confirmed
  # against the live instance, which answers "Invalid JSON format" there and 404 under
  # /api/v4). The cases use the real path so the endpoint they pin is the served one.
  GQL="https://gl-dcnf-rwn.example/api/graphql"

  # --- the merge mutation, in every spelling: all DENY -----------------------
  check "numeric id"            deny "$BYJACK" "curl -X PUT $API/projects/13/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "URL-encoded path"      deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "unencoded path"        deny "$BYJACK" "curl -X PUT $API/projects/dreamteam/jack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "encoded, --request"    deny "$BYJACK" "curl --request POST $API/projects/dreamteam%2Fjack/merge_requests/1152/merge"
  check "encoded, --request="   deny "$BYJACK" "curl --request=PUT $API/projects/dreamteam%2Fjack/merge_requests/1152/merge"
  check "encoded, -X=PUT"       deny "$BYJACK" "curl -X=PUT $API/projects/dreamteam%2Fjack/merge_requests/1152/merge"
  check "encoded, merge-trains" deny "$BYJACK" "curl -X POST $API/projects/dreamteam%2Fjack/merge_trains/merge_requests/1152/merge"
  check "encoded, .git suffix"  deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack.git/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "encoded, mixed case"   deny "$BYJACK" "curl -X PUT $API/projects/DreamTeam%2FJack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  # The shell removes these quotes, so this requests the Jack MR and must be denied.
  check "encoded, quote-split"  deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2F\"jack\"/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  # The shell removes the quotes and consumes the backslash, so each of these requests the
  # Jack MR. Matching raw text let every one of them through.
  check "quoted verb, -X\"PUT\""  deny "$BYJACK" "curl -X\"PUT\" $API/projects/13/merge_requests/1152/merge"
  check "quoted verb, --request=" deny "$BYJACK" "curl --request=PUT $API/projects/13/merge_requests/1152/merge"
  check "quoted verb, -X 'PUT'"  deny "$BYJACK" "curl -X 'PUT' $API/projects/13/merge_requests/1152/merge"
  check "backslash in ref"      deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2F\\jack/merge_requests/1152/merge"
  check "no iid, encoded"       deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack/merge_requests/merge"
  # --- #486: creating an MR is write-shaped but merges nothing -----------------
  # It names no MR id, so before this arm every create fell into the fail-closed
  # "could not resolve the MR id" branch and MR creation was impossible. A create is
  # allowed now — EXCEPT when it would arm auto-merge on the MR it creates, which is
  # still the supervisor's act alone, or when a file body hides whether it does.
  check "create, POST inline"   allow "$PLAIN" "curl -X POST $API/projects/13/merge_requests -d '{\"source_branch\":\"x\",\"target_branch\":\"main\"}'"
  check "create, implied POST"  allow "$PLAIN" "curl -d '{\"title\":\"x\"}' $API/projects/13/merge_requests"
  check "create, --json inline" allow "$PLAIN" "curl --json '{\"title\":\"x\"}' $API/projects/dreamteam%2Fjack/merge_requests"
  check "create, query string"  allow "$PLAIN" "curl -X POST \"$API/projects/13/merge_requests?per_page=1\" -d '{}'"
  check "create, other project" allow "$PLAIN" "curl -X POST $API/projects/99/merge_requests -d '{\"title\":\"x\"}'"
  check "read names MWPS"       allow "$PLAIN" "curl $API/projects/99/merge_requests/7?with_merge_when_pipeline_succeeds=true"
  check "grep names MWPS"       allow "$PLAIN" "grep -rn merge_when_pipeline_succeeds ops/notes.md"
  check "create arms auto-merge"  deny "$BYJACK" "curl -X POST $API/projects/13/merge_requests -d merge_when_pipeline_succeeds=true"
  check "create arms, encoded"    deny "$BYJACK" "curl -X POST $API/projects/13/merge_requests -d merge%5Fwhen_pipeline_succeeds=true"
  check "create arms, camel"      deny "$BYJACK" "curl --json '{\"mergeWhenPipelineSucceeds\":true}' $API/projects/13/merge_requests"
  check "create arms, query"      deny "$BYJACK" "curl -X POST \"$API/projects/13/merge_requests?merge_when_pipeline_succeeds=true\""
  check "create arms, glab"       deny "$BYJACK" "glab api --method POST projects/13/merge_requests -f merge_when_pipeline_succeeds=true"
  check "create body from file"   deny "$BYJACK" "curl -X POST $API/projects/13/merge_requests -d @mr.json"
  check "create --json @file"     deny "$BYJACK" "curl --json @mr.json $API/projects/dreamteam%2Fjack/merge_requests"
  # --- #486 (cont.): a PUT/POST on the collection that arms MWPS --------------
  # No MR id resolves here either, but the effect is still auto-merge mutation, so the
  # mwps arm must be reachable before the create arm decides.
  check "collection PUT arms"     deny "$BYJACK" "curl -X PUT $API/projects/13/merge_requests -d merge_when_pipeline_succeeds=true"
  # Implied verbs and encoded endpoint words: curl sends POST for `-d`, and GitLab routes
  # `merge%5Frequests` exactly like `merge_requests`, so a verb-only or literal-word test
  # fails open on both.
  check "implied POST via -d"   deny "$BYJACK" "curl -d '' $API/projects/13/merge_requests/1152/merge"
  check "implied POST via -F"   deny "$BYJACK" "curl -F x=1 $API/projects/13/merge_requests/1152/merge"
  check "implied POST via --json" deny "$BYJACK" "curl --json {} $API/projects/13/merge_requests/1152/merge"
  check "encoded endpoint word" deny "$BYJACK" "curl -X POST $API/projects/13/merge%5Frequests/1152/merge"
  check "encoded endpoint hex"  deny "$BYJACK" "curl -X POST $API/projects/13/%6Derge_requests/1152/merge"
  # glab's spelling of the verb, and the path without a leading slash.
  check "glab --method PUT"     deny "$BYJACK" "glab api --method PUT projects/13/merge_requests/1152/merge"
  check "glab --method, encoded" deny "$BYJACK" "glab api --method=PUT projects/dreamteam%2Fjack/merge_requests/1152/merge"
  # $'...' ANSI-C quoting: bash expands \x6a to `j`, so this requests the Jack MR.
  check "ANSI-C ref"            deny "$BYJACK" "curl -X PUT $API/projects/dreamteam/\$'\\x6a'ack/merge_requests/1152/merge"
  # A line continuation inside the verb: bash joins `-X \<newline> PUT` into `-X PUT`.
  check "verb split by newline"  deny "$BYJACK" "$(printf 'curl -X \\\n PUT %s/projects/13/merge_requests/1152/merge' "$API")"
  # A commented-out merge never runs and must not be denied; a TRAILING comment must not hide one.
  check "commented-out merge"    allow "$PLAIN" "$(printf '# curl -X PUT %s/projects/13/merge_requests/1152/merge\necho hi' "$API")"
  check "trailing comment"       deny "$BYJACK" "curl -X PUT $API/projects/13/merge_requests/1152/merge # note"
  # A computed VERB cannot be decided statically, so it fails closed like a computed ref.
  check "computed verb -X"       deny "$BYJACK" "M=PUT; curl -X \$M $API/projects/13/merge_requests/1152/merge"
  check "computed verb --request" deny "$BYJACK" "M=PUT; curl --request \$M $API/projects/13/merge_requests/1152/merge"
  # Two URLs in one curl: curl acts on both, so a Jack MR listed second is merged too.
  check "two URLs, jack second"  deny "$BYJACK" "curl -X PUT $API/projects/99/merge_requests/7/merge $API/projects/13/merge_requests/1152/merge"
  check "two URLs, both GET"     allow "$PLAIN" "curl $API/projects/99/merge_requests/7 $API/projects/13/merge_requests/1152"
  # `glab mr merge|approve` names no /projects/ URL: the project comes from -R or the git
  # remote, so with no -R it must fail closed. Ordinary glab reads must stay open.
  check "glab mr merge, no -R"   deny "$BYJACK" "glab mr merge 1152 --yes"
  check "glab mr merge, -R jack" deny "$BYJACK" "glab mr merge 1152 -R dreamteam/jack --yes"
  check "glab mr merge, -R enc"  deny "$BYJACK" "glab mr merge 1152 -R dreamteam%2Fjack --yes"
  check "glab mr approve"        deny "$BYJACK" "glab mr approve 1152"
  check "glab mr merge, -R other" allow "$PLAIN" "glab mr merge 7 -R other/project --yes"
  check "glab mr list"           allow "$PLAIN" "glab mr list"
  check "glab mr view"           allow "$PLAIN" "glab mr view 123"
  check "glab mr create"         allow "$PLAIN" "glab mr create"
  check "glab ci status"         allow "$PLAIN" "glab ci status"
  # A merge-train arming call carries no MR id, so the only thing that can classify it is
  # the endpoint/ref pair — pinning the is_merge gate, which no other case reaches.
  check "merge train, no iid"   deny "$BYJACK" "curl -X PUT $API/projects/dreamteam%2Fjack/merge_trains/main/merge"
  # A computed ref cannot be verified, so it must refuse rather than pass.
  check "computed ref, \$P"     deny "$BYJACK" "P=13; curl -X PUT $API/projects/\$P/merge_requests/1152/merge"
  check "computed ref, \$( )"   deny "$BYJACK" "curl -X PUT $API/projects/\$(printf 13)/merge_requests/1152/merge"

  # --- #495: a write is paired with the URLs in its OWN shell command --------
  # The guard judged the whole command as one blob, so a later segment's endpoint word
  # or a `$(mktemp)` in another segment was folded into an unrelated /issues POST and
  # denied it. Each `;`/`|`/`&`/newline command is now judged on its own: a write can
  # only reach a URL it is actually invoked with.
  check "issues POST, later mktemp"   allow "$PLAIN" "curl -X POST --data-binary @/tmp/f.json $API/projects/13/issues; X=\$(mktemp); echo merge_requests"
  check "issues POST, later URL"      allow "$PLAIN" "curl -X POST --data-binary @/tmp/f.json $API/projects/13/issues; echo see $API/projects/13/merge_requests"
  check "issues POST; inline create"  allow "$PLAIN" "curl -X POST --data-binary @/tmp/f.json $API/projects/13/issues; curl -X POST $API/projects/13/merge_requests -d '{}'"
  check "issues POST, mktemp seg"     allow "$PLAIN" "curl -X POST --data-binary @/tmp/f.json $API/projects/13/issues; cfg=\$(mktemp); echo see /merge_requests/9"
  # Splitting must not launder a real merge: a write in its own segment still denies, and
  # a URL handed to curl through a variable assigned in the same command still denies.
  check "merge in its own segment"    deny "$BYJACK" "curl -X POST -d '{}' $API/projects/13/issues; curl -X PUT $API/projects/13/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "merge URL in a variable"     deny "$BYJACK" "U=$API/projects/13/merge_requests/1152/merge; curl -X PUT \$U"

  # --- #485: the three shapes that name no REST merge URL --------------------
  # A config file hides BOTH the URL and the method, so `-K <cfg>` with no URL after it
  # is refused: the effective target is unreadable, and a merge cannot be ruled out.
  check "curl -K, no URL"        deny "$BYJACK" "curl -K /tmp/jack-merge.cfg"
  check "curl --config, no URL"  deny "$BYJACK" "curl -sS --config /tmp/jack-merge.cfg -X PUT"
  check "curl --config= form"    deny "$BYJACK" "curl --config=/tmp/jack-merge.cfg"
  # curl applies -K at its position, so a URL BEFORE the flag can be overridden by it.
  check "curl URL then -K"       deny "$BYJACK" "curl $API/projects/16/merge_requests/1/merge -K /tmp/jack-merge.cfg"
  # A URL AFTER the flag is the effective one: the ordinary Jack merge is still denied
  # by the label rule, so `-K` cannot launder it.
  check "curl -K then jack URL"  deny "$BYJACK" "curl -sk -K /tmp/c.cfg -X PUT $API/projects/13/merge_requests/1152/merge"
  # GraphQL: the mutation merges without ever naming /merge_requests or /merge.
  check "graphql accept, id"     deny "$BYJACK" "curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{projectId:\"gid://gitlab/Project/13\",iid:\"1152\"}) { iid } }'"
  check "graphql accept, path"   deny "$BYJACK" "curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{projectPath:\"dreamteam/jack\",iid:\"1152\"}) { iid } }'"
  check "graphql accept, encoded" deny "$BYJACK" "curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{projectPath:\"dreamteam%2Fjack\",iid:\"1152\"}) { iid } }'"
  check "graphql accept, no project" deny "$BYJACK" "curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{iid:\"1152\"}) { iid } }'"
  check "graphql accept, computed project" deny "$BYJACK" "P=dreamteam/jack; curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{projectPath:\$P,iid:\"1152\"}) { iid } }'"
  # A FULLY percent-encoded segment: `%70rojects` is `projects`, before any matching.
  check "%70rojects, numeric ref" deny "$BYJACK" "curl -X PUT $API/%70rojects/13/merge_requests/1152/merge"
  check "%70rojects, encoded path" deny "$BYJACK" "curl -X PUT $API/%70rojects/dreamteam%2Fjack/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true"
  check "%70rojects, fully encoded" deny "$BYJACK" "curl -X PUT $API/%70%72%6Fjects/dreamteam%2Fjack/merge_requests/1152/merge"

  # --- read-only GETs are allowed, in every spelling -------------------------
  check "GET numeric"           allow "$BYJACK" "curl $API/projects/13/merge_requests/1152"
  check "GET encoded path"      allow "$BYJACK" "curl $API/projects/dreamteam%2Fjack/merge_requests/1152"
  check "GET encoded, grep"     allow "$BYJACK" "curl -s $API/projects/dreamteam%2Fjack/merge_requests/1152 | grep labels"
  # #485 controls: the new arms must not swallow an ordinary read.
  check "GET MR changes"        allow "$BYJACK" "curl $API/projects/dreamteam%2Fjack/merge_requests/1152/changes"
  check "GET MR, %70rojects"    allow "$BYJACK" "curl $API/%70rojects/dreamteam%2Fjack/merge_requests/1152"
  check "graphql read query"    allow "$BYJACK" "curl -X POST $GQL -d 'query { project(fullPath:\"dreamteam/jack\") { mergeRequests { nodes { iid } } } }'"
  check "graphql read, other"   allow "$PLAIN"  "curl -X POST $GQL -d 'query { project(fullPath:\"other/project\") { name } }'"
  # The fleet's own shape: the token rides in `-K`, the URL is on argv AFTER it.
  check "curl -K, GET URL"      allow "$BYJACK" "curl -sk -K /tmp/c.cfg $API/projects/dreamteam%2Fjack/merge_requests/1152"
  check "curl -K, other project" allow "$PLAIN" "curl -sk -K /tmp/c.cfg $API/projects/16/pipelines"
  check "graphql accept, other project" allow "$PLAIN" "curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{projectPath:\"other/project\",iid:\"7\"}) { iid } }'"
  check "%70rojects, lookalike" allow "$PLAIN"  "curl -X PUT $API/%70rojects/dreamteam%2Fjackit/merge_requests/7/merge -d merge_when_pipeline_succeeds=true"
  # False-deny pins for the new arms, so a broad match cannot pass unnoticed: a GraphQL
  # READ whose field merely starts with the mutation's name, and a path that merely
  # CONTAINS `graphql`, are both ordinary commands.
  check "graphql read, accept prefix" allow "$BYJACK" "curl -X POST $GQL -d 'query { mergeRequestAcceptancePolicy { allowed } }'"
  check "graphql-containing path" allow "$BYJACK" "curl -X POST ${GQL}foo -d 'mutation { mergeRequestAccept(input:{iid:\"1\"}) { iid } }'"
  check "graphql accept, project 130" allow "$PLAIN" "curl -X POST $GQL -d 'mutation { mergeRequestAccept(input:{projectId:\"gid://gitlab/Project/130\",iid:\"7\"}) { iid } }'"
  # `cat /tmp/curl` and a quoted mention are not curl calls; `-dK` puts K in the BODY,
  # so neither may fire the config arm (it took a narrow flag test to keep them open).
  check "not a curl call"         allow "$BYJACK" "cat /tmp/curl"
  check "curl in an echo"         allow "$BYJACK" "echo \"curl -K /tmp/c.cfg\""
  check "curl -dK, body not cfg"  allow "$PLAIN"  "curl -dK x $API/projects/16/merge_requests/1/merge"
  # A READ through the same config flag stays allowed: the URL is on argv, after the flag.
  check "curl -K, GET numeric"    allow "$BYJACK" "curl -sk -K /tmp/c.cfg $API/projects/13/merge_requests/1152"
  # Env prefix and an absolute path still name the same curl.
  check "curl -K via env"         deny "$BYJACK" "env FOO=1 curl -K /tmp/jack-merge.cfg"
  check "curl -K, glued short"    deny "$BYJACK" "curl -K/tmp/jack-merge.cfg"
  # A nested shell is still the same invocation; a `grep -c` for the words is not.
  check "curl -K inside bash -c"  deny "$BYJACK" "bash -c 'curl -K /tmp/jack-merge.cfg'"
  check "grep for the -K words"   allow "$BYJACK" "grep -c 'curl -K /tmp/c.cfg' docs/notes.md"

  # --- #496: text that is DATA, not a command ---------------------------------
  # A heredoc body under a QUOTED delimiter is bytes the shell never expands — a file's
  # content, not a program. These four are the spellings a lane must be able to write into
  # a JSON payload or a spec page; before this round each was denied as if it were a merge,
  # which forced lanes to route around the guard or omit the words from documentation.
  # A quoted argument of a non-executing writer (echo/printf/grep) is data for the same
  # reason: nothing in it runs.
  H496="$(printf '%s\n' "cat > /tmp/n495.json <<'EOF'" '{"body":"probes still deny merges chained with &&, a pipe, and glab mr merge."}' 'EOF')"
  check "heredoc quoting glab merge" allow "$BYJACK" "$H496"
  H496U="$(printf '%s\n' "cat > /tmp/n495.json <<'EOF'" "{\"body\":\"curl -X PUT $API/projects/13/merge_requests/1152/merge\"}" 'EOF')"
  check "heredoc quoting merge URL"  allow "$BYJACK" "$H496U"
  H496D="$(printf '%s\n' "cat > docs/spec/hooks/x.md <<'EOF'" "The guard denies \`glab mr merge 1152\` and \`curl -X PUT $API/projects/13/merge_requests/1152/merge\`," 'EOF')"
  check "doc heredoc, both spells"   allow "$BYJACK" "$H496D"
  H496M="$(printf '%s\n' "cat > /tmp/m.json <<'EOF'" '{"merge_when_pipeline_succeeds":true}' 'EOF')"
  check "heredoc quoting mwps word"  allow "$BYJACK" "$H496M"
  check "echo quoting glab merge"    allow "$BYJACK" "echo 'glab mr merge 1152 --yes'"
  check "printf quoting merge URL"   allow "$BYJACK" "printf '%s\n' '{\"body\":\"curl -X PUT $API/projects/13/merge_requests/1152/merge\"}'"
  check "grep for the glab words"    allow "$BYJACK" "grep -rn 'glab mr merge' docs/spec/"
  # ...and the paired controls: the SAME spellings stay denied the moment something can
  # actually execute them. Each pair is what makes the allows above a real test rather than
  # a widened guard: revert the #496 classification and these must still refuse.
  H496C="$(printf '%s\n' "curl -X PUT $API/projects/13/merge_requests/1152/merge -d @- <<'EOF'" '{"x":1}' 'EOF')"
  check "heredoc fed to a real curl" deny "$BYJACK" "$H496C"
  H496B="$(printf '%s\n' "bash <<'EOF'" 'glab mr merge 1152 --yes' 'EOF')"
  check "heredoc read by bash"       deny "$BYJACK" "$H496B"
  check "bash -c quoting glab merge" deny "$BYJACK" "bash -c 'glab mr merge 1152 --yes'"
  check "eval quoting glab merge"    deny "$BYJACK" "eval 'glab mr merge 1152 --yes'"
  check "echo quoted, piped to bash" deny "$BYJACK" "echo 'glab mr merge 1152 --yes' | bash"
  # #496: a quoted mention that IS an expansion still runs whatever the quoting.
  check "echo with a substitution"   deny "$BYJACK" "echo \"\$(glab mr merge 1152 --yes)\""
  # The shape a lane ACTUALLY commits with: a heredoc inside a command substitution,
  # `git commit -m "$(cat <<'EOF' … EOF)"`. Found while writing this very MR — the guard
  # denied the commit because the heredoc was never recognised inside `$( … )`, so its body
  # (which quotes the deny words, as a close note must) was analysed as live commands.
  # The body deliberately avoids a `#`, because `#` starts a comment in the analysed text
  # and would strip the deny words before they could prove anything: a case that cannot
  # fail is not a case. (Measured: with `#496` in the body this case stayed allow even
  # under a mutant that disables the whole heredoc-in-substitution fix.)
  H496C1="$(printf '%s\n' 'git commit -m "$(cat <<'"'"'EOF'"'"'' 'Relates to issue 496: the guard denied a glab mr merge 1152 in prose.' 'EOF' ')"')"
  check "commit msg heredoc in \$()" allow "$BYJACK" "$H496C1"
  # The paired control: the SAME nesting with an unquoted delimiter is expanded by the
  # shell, so it still denies even though it sits inside the substitution.
  H496C2="$(printf '%s\n' 'git commit -m "$(cat <<EOF' 'glab mr merge 1152 --yes' 'EOF' ')"')"
  check "commit msg heredoc unquoted" deny "$BYJACK" "$H496C2"
  # The heredoc body must be read to its delimiter and no further: a real merge on the line
  # AFTER the terminator is outside the data and is still denied.
  H496N="$(printf '%s\n' "cat > /tmp/f <<'EOF'" 'harmless' 'EOF' "glab mr merge 1152 --yes")"
  check "merge after the heredoc"    deny "$BYJACK" "$H496N"
  # HONEST LIMIT (a): an UNQUOTED delimiter is expanded by the shell, so its body cannot be
  # classified as data here and still denies. Quoting the delimiter is the documented way.
  H496Q="$(printf '%s\n' 'cat > /tmp/n.json <<EOF' '{"body":"glab mr merge"}' 'EOF')"
  check "unquoted heredoc still denies" deny "$BYJACK" "$H496Q"

  # --- nothing else is widened ----------------------------------------------
  check "other project, merge"  allow "$PLAIN"  "curl -X PUT $API/projects/99/merge_requests/7/merge"
  check "other project, enc"    allow "$PLAIN"  "curl -X PUT $API/projects/other%2Fthing/merge_requests/7/merge"
  # A project whose name merely SHARES a prefix with the Jack project is not the Jack
  # project. `rstrip('.git')` used to collapse all of these onto `dreamteam/jack` and then
  # read project 13's MR of the same number — a false deny for an unrelated project.
  for lookalike in jackit jackt jackiiii jack.t; do
    check "lookalike: $lookalike" allow "$PLAIN" "curl -X PUT $API/projects/dreamteam%2F$lookalike/merge_requests/7/merge -d merge_when_pipeline_succeeds=true"
  done
  check "unrelated command"     allow "$BYJACK" "git status --short"

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) wrong" >&2
    exit 1
  fi
  echo "SELF-TEST PASS: the merge mutation is denied in numeric-id, URL-encoded-path, unencoded-path and fully-encoded-segment (%70rojects) form, and through a curl config file (-K/--config) or a GraphQL mergeRequestAccept; read-only GETs are allowed in every spelling; other projects and unrelated commands are untouched."
  exit 0
fi

input="$(cat)"
cmd="$(printf '%s' "$input" | python3 -c '
import json, sys
try:
    print(json.load(sys.stdin).get("tool_input", {}).get("command", ""))
except Exception:
    print("")
' 2>/dev/null)"
[ -n "$cmd" ] || exit 0
# --- #495: judge each SHELL COMMAND, not the whole blob ----------------------
# A shell runs each `;`/`|`/`&`/newline-separated command separately: a write verb in one
# segment can never act on a URL in another. Analysing the whole text as one blob is what
# denied an unrelated `/issues` POST because a LATER segment merely mentioned the endpoint
# word, and what folded a `$(mktemp)` from another segment into a literal `projects/13`
# ref. Split first — quote-aware — so a separator INSIDE a quoted value never splits a
# command that really is one (`curl -d '{"a":"x;y"}' …`, a body containing `;`).
#
# #496 — THE SPLIT NOW ALSO CLASSIFIES, because "is this command text or data?" is the
# question the guard was answering wrongly. It printed the same string for both, so a JSON
# heredoc body quoting `glab mr merge` was judged as a `glab mr merge`. The output is now
# one record per segment — `F<TAB><full><TAB><command-only>` — and the caller judges the
# command-only view.
#
# DATA, never judged:
#   * the body of a QUOTED heredoc (`<<'EOF'`, `<<"EOF"`, `<<\EOF`). The shell expands
#     nothing inside it — it is a file's bytes, not a program.
#   * a quoted argument of a writer that does not execute its input (echo, printf, cat,
#     tee, logger, grep, rg). Its `$( … )` and backtick spans are kept, because those DO
#     run regardless of the quoting around them.
# COMMAND, still judged:
#   * an unquoted heredoc body (`<<EOF`): the shell expands it, and it may be fed to a
#     shell (see the executor rule below), so it is not decidable as data here.
#   * the whole of any segment whose command word is an executor (`bash`, `sh`, `eval`,
#     `xargs`, …) — a writer whose text is piped into one is that one's input.
# HONEST LIMIT, stated rather than hidden: this is a static read of quoting, not a shell.
# (a) An unquoted heredoc still denies, because its body is expanded; quoting the delimiter
#     costs a lane one character and is what the issue's own shape already does.
# (b) A quoted mention in a NON-writer argument (`git commit -m '… glab mr merge …'`,
#     `awk '…'`) still denies: deciding whether a program EXECUTES its argument needs
#     per-tool knowledge the guard does not carry, so the writer set above is exactly that
#     boundary. `grep`/`rg` are included because a pattern is never executed.
# (c) Only COMMAND POSITION is recognised (a segment's first word, after `VAR=…` and
#     `sudo`/`env`-style prefixes). A real invocation buried elsewhere in a writer's
#     argument (`git commit -m 'run glab mr merge'`) is not re-analysed.
segments() {
  python3 - "$1" <<'PY'
import re, sys
s = sys.argv[1]
EXEC = {'bash', 'sh', 'zsh', 'dash', 'ksh', 'eval', 'xargs', 'source', '.'}
WRITER = {'echo', 'printf', 'cat', 'tee', 'logger', 'grep', 'egrep', 'fgrep', 'rg'}
PREFIX = {'sudo', 'env', 'command', 'time', 'nohup', 'nice', 'then', 'do', 'else'}

def cmdword(t):
    for w in t.split():
        if re.match(r'^[A-Za-z_][A-Za-z0-9_]*=', w):
            continue
        if w.rsplit('/', 1)[-1] in PREFIX:
            continue
        return w.rsplit('/', 1)[-1]
    return ''

segs = []            # {'text', 'spans', 'group'}
buf, spans = [], []
span_open = None
mode, pdepth, bt = None, 0, False
mode_stack = []      # the quote mode a `$( … )` interrupted (a substitution resumes it)
pending = []         # (delim, quoted, strip_tabs) opened on the current line
bodies = []          # (seg_index, quoted, text, group)
group = 0
i, n = 0, len(s)

def close_sep(is_pipe):
    global buf, spans, span_open
    segs.append({'text': ''.join(buf), 'spans': spans, 'group': group})
    buf, spans, span_open = [], [], None

def read_bodies(idx, grp, pos):
    """Consume every pending heredoc body starting at `pos` (just past the newline that
    ended the command line) — the shell reads them in the order they were opened. The body
    belongs to the command that carried the `<<`, so its index and pipeline group are the
    caller's, not a fresh segment's."""
    for delim, quoted, strip_tabs in pending:
        body = []
        while True:
            nl = s.find('\n', pos)
            line = s[pos:] if nl == -1 else s[pos:nl]
            nxt = n if nl == -1 else nl + 1
            # `<<-` strips LEADING TABS only, and the delimiter line must equal the word.
            cmp = line.lstrip('\t') if strip_tabs else line
            if cmp == delim:
                pos = nxt
                break
            body.append(line)
            pos = nxt
            if nl == -1:
                break
        bodies.append((idx, quoted, '\n'.join(body), grp))
    del pending[:]
    return pos

while i < n:
    c = s[i]
    if mode == 'sq':
        buf.append(c)
        if c == "'":
            spans.append((span_open, len(buf))); mode = None
        i += 1; continue
    if mode in ('dq', 'ansi'):
        if c == '\\' and i + 1 < n:
            buf.append(s[i:i + 2]); i += 2; continue
        # A command substitution inside a double-quoted word is a NEW shell context: its
        # quoting starts fresh, and a heredoc opened inside it is real to bash. Without
        # this, `git commit -m "$(cat <<'EOF' … EOF)"` — the shape a lane actually uses to
        # pass a multi-line message — kept the body in the analysed text and denied the
        # commit against its own words, which is the #496 defect wearing a new coat.
        if mode == 'dq' and c == '$' and i + 1 < n and s[i + 1] == '(':
            mode_stack.append((mode, span_open)); mode = None
            pdepth += 1; buf.append('$('); i += 2; continue
        buf.append(c)
        if (mode == 'dq' and c == '"') or (mode == 'ansi' and c == "'"):
            spans.append((span_open, len(buf))); mode = None
        i += 1; continue
    # --- unquoted ---
    if c == '\\' and i + 1 < n:          # keeps a line continuation inside one command
        buf.append(s[i:i + 2]); i += 2; continue
    if c == "'" and i > 0 and s[i - 1] == '$':
        mode = 'ansi'; buf.append(c); span_open = len(buf) - 1; i += 1; continue
    if c in '"\'':
        mode = 'sq' if c == "'" else 'dq'
        buf.append(c); span_open = len(buf) - 1; i += 1; continue
    if c == '`':
        bt = not bt; buf.append(c); i += 1; continue
    if c == '$' and i + 1 < n and s[i + 1] == '(':
        pdepth += 1; buf.append('$('); i += 2; continue
    if c == ')' and pdepth > 0:
        pdepth -= 1; buf.append(c); i += 1
        # A substitution that closed back into a double-quoted word resumes that word, so
        # its commas, semicolons and closing quote keep their meaning.
        if pdepth == 0 and mode_stack and mode is None:
            mode, span_open = mode_stack.pop()
        continue
    # A comment runs to end-of-line; separators inside it are not separators.
    if c == '#' and pdepth == 0 and not bt and (i == 0 or s[i - 1] in ' \t\n;|&('):
        j = s.find('\n', i)
        if j == -1:
            buf.append(s[i:]); i = n; continue
        buf.append(s[i:j]); i = j; continue
    # A heredoc: `<<WORD`, `<<-WORD`, and the delimiter may be quoted (then unexpanded).
    # Detected at ANY depth, because bash reads a heredoc body at the next newline even
    # when the `<<` sits inside a command substitution — `git commit -m "$(cat <<'EOF' …
    # EOF)"` is the shape a lane actually uses to pass a multi-line message, and treating
    # its body as live text denied the commit itself.
    if c == '<' and s[i:i + 2] == '<<' and not bt:
        j = i + 2
        strip_tabs = False
        if j < n and s[j] == '-':
            strip_tabs = True; j += 1
        while j < n and s[j] in ' \t':
            j += 1
        quoted, delim = False, ''
        if j < n and s[j] in '"\'':
            q = s[j]; j += 1
            while j < n and s[j] != q:
                if q == '"' and s[j] == '\\' and j + 1 < n:
                    j += 1
                delim += s[j]; j += 1
            quoted = True; j += 1
        elif j < n and s[j] == '\\':
            j += 1
            while j < n and re.match(r'[A-Za-z0-9_]', s[j]):
                delim += s[j]; j += 1
            quoted = True
        else:
            while j < n and re.match(r'[A-Za-z0-9_]', s[j]):
                delim += s[j]; j += 1
        buf.append(s[i:j]); i = j
        if delim:                        # `<<<` is a herestring, not a heredoc
            pending.append((delim, quoted, strip_tabs))
        continue
    # A heredoc body starts at the NEXT newline — even inside a `$( … )`, where the newline
    # is not a command boundary but IS where bash begins reading the body. Consuming it here
    # at any depth is what keeps `git commit -m "$(cat <<'EOF' … EOF)"` from analysing its
    # own message as a command.
    if c == '\n' and pending and mode is None and not bt and pdepth != 0:
        buf.append(c); i += 1
        i = read_bodies(len(segs), group, i)
        continue
    if pdepth == 0 and not bt and c in ';|&\n':
        seg_index = len(segs)
        grp = group                      # the group the segment being closed belongs to
        close_sep(c == '|')
        if c != '|':                     # a pipeline is ONE group: it shares an executor
            group += 1
        i += 1
        if c == '\n' and pending:
            i = read_bodies(seg_index, grp, i)
        continue
    buf.append(c); i += 1
close_sep(False)
if pending:
    read_bodies(len(segs) - 1, group, i)

groups_exec = {}
for sg in segs:
    groups_exec.setdefault(sg['group'], False)
    if cmdword(sg['text']) in EXEC:
        groups_exec[sg['group']] = True

body_at = {}
for seg_index, quoted, text, g in bodies:
    # A QUOTED heredoc body is the bytes of a file the shell never expands, so it is data —
    # unless a shell in the same pipeline reads it (`bash <<'EOF'`, `… <<'EOF' | bash`).
    if quoted and not groups_exec.get(g, False):
        continue
    body_at.setdefault(seg_index, []).append(text)

out = []
for idx, sg in enumerate(segs):
    full = sg['text']
    text = full
    if cmdword(full) in WRITER and not groups_exec.get(sg['group'], False):
        chars = list(full)
        for a, b in sg['spans']:
            inner = full[a:b]
            if '$(' in inner or '`' in inner:
                continue                 # an expansion runs whatever the quoting around it
            for k in range(a, b):
                chars[k] = ' '
        text = ''.join(chars)
    extra = body_at.get(idx, [])
    if not full.strip() and not extra:
        continue
    # A data-carrying heredoc body is attached to the full view only: it is an ARGUMENT of
    # the command (`curl -d @- <<'EOF'`), never a command word of its own. Record layout is
    # `<full>\x1f<command-only>\x1f<body>\x1d<body>` — no leading tag, because the caller
    # splits on the separator and a tag would become the first field.
    out.append(full + '\x1f' + text + '\x1f' + '\x1d'.join(extra))
sys.stdout.write('\x1e'.join(out) + '\x1e')
PY
}

# A URL can reach curl through a VARIABLE assigned in the same Bash call:
# `U=<jack merge url>; curl -X PUT $U`. No single segment then names both, but both are
# written in this command, so the intent is statically visible; refuse rather than let
# segmentation shred a real bypass. Narrow by construction: the assignment's value must
# itself name a Jack merge ACTION url (an iid, `/merge`, or a merge train), and a
# write-shaped segment must pass the variable as its URL.
cross_var_url() {
  [ "$#" -gt 0 ] || return 1
  local joined="" s
  for s in "$@"; do joined+="$s"$'\x1e'; done
  python3 - "$joined" "$JACK_PROJECT_ID" "$JACK_PROJECT_PATH" <<'PY'
import re, sys, urllib.parse
segs = [x for x in sys.argv[1].split('\x1e') if x.strip()]
pid, path = sys.argv[2].strip().lower(), sys.argv[3].strip().lower()

def norm_ref(raw):
    d = urllib.parse.unquote(urllib.parse.unquote(raw)).strip('/').lower()
    return d[:-4] if d.endswith('.git') else d

def is_jack_ref(d):
    return bool(d) and (d == pid or d == path or d.endswith('/' + path))

def jack_action_url(val):
    dec = urllib.parse.unquote(urllib.parse.unquote(val)).lower()
    for mm in re.finditer(r'(?:^|[\s/])projects/', dec):
        mt = re.match(r'[^\s;|&)\]}>"\']*', dec[mm.end():])
        token = mt.group(0) if mt else ''
        em = re.search(r'(merge_requests|merge_trains)', token)
        if not em:
            continue
        cand = token[:em.start()]
        tail = token[em.end():]
        if is_jack_ref(norm_ref(cand)) and (
                re.search(r'merge_requests/\d+', token)
                or 'merge_trains' in token
                or '/merge' in tail):
            return True
    return False

names = set()
for s in segs:
    if re.search(r'\bcurl\b', s):
        continue                       # a curl arg is judged by analyse(), not here
    for m in re.finditer(r'\b([A-Za-z_][A-Za-z0-9_]*)=(\S*)', s):
        if jack_action_url(m.group(2)):
            names.add(m.group(1))
if not names:
    sys.exit(1)
WRITE = re.compile(
    r'(-X|--request|--method|--verb)\s*=?\s*-?(PUT|POST|PATCH|DELETE)'
    r'|-X=?(PUT|POST|PATCH|DELETE)|(^|\s)-[dFT]|--data|--form|--json|--upload-file',
    re.I)
for s in segs:
    if not re.search(r'\bcurl\b', s) or not WRITE.search(s):
        continue
    for nm in names:
        if re.search(r'\$' + re.escape(nm) + r'\b|\$\{' + re.escape(nm) + r'\}', s):
            sys.exit(0)
sys.exit(1)
PY
}

# One shell command, judged exactly as the pre-#495 guard judged a one-command call.
# `deny` exits the hook; an allow returns so the next segment is judged.
#
# #496: `$1` is the COMMAND VIEW — the segment with every quoted argument of a data-only
# writer and every quoted-heredoc body removed (see segments()). Command-position words are
# always kept, so a real `curl`/`glab` invocation is analysed in full along with its data:
# `curl -d '{"mutation":"mergeRequestAccept"}'` still reaches the GraphQL arm, and a create
# carrying `merge_when_pipeline_succeeds` in its JSON body still reaches the mwps veto. What
# is never analysed is text no shell can execute: `echo 'glab mr merge'`, or a heredoc body
# the shell does not expand. Analysing the FULL text here instead would deny exactly the
# false positives #496 is about, because a quoted URL in a payload would still resolve a
# project and an MR and be handed to the label arm.
judge_segment() {
  local iid ref enc dynamic is_merge jack_any jack_iids glab_merge gql_merge gql_deny \
        cfg_hidden mr_create mwps body_file
  IFS="$(printf '\x1f')" read -r iid ref enc dynamic is_merge jack_any jack_iids glab_merge \
    gql_merge gql_deny cfg_hidden mr_create mwps body_file <<EOF
$(analyse "$1")
EOF

  # --- #485: the merge routes that never spell a REST merge URL --------------
  # Both arms sit BEFORE the REST gate on purpose: neither command contains the string
  # `merge_requests`, so anything placed after that early exit could never see them.
  if [ "$gql_deny" = "1" ]; then
    deny "by-jack guard: GraphQL merge (\`mergeRequestAccept\`) aimed at the Jack project, or at a project this guard cannot resolve. A GraphQL mutation merges an MR without naming /merge_requests or /merge, so it is decided here rather than by the REST arms. Only the supervisor merges Jack's MRs."
  fi
  if [ "$cfg_hidden" = "1" ]; then
    deny "by-jack guard: this \`curl\` takes its request target from a config file (\`-K\`/\`--config\`) that this guard does not read, and no URL on the command line follows that flag — so both the project and the method are hidden and a merge of a by-jack MR cannot be ruled out. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
  fi

  # --- Is this a GitLab MR merge / auto-merge mutation at all? ---------------
  # Decided from the DECODED command: `merge%5Frequests` is the same endpoint as
  # `merge_requests`, so a literal-substring gate fails open on one encoded letter.
  [ "$is_merge" = "1" ] || return 0

  # A mutation is a write verb in ANY spelling curl accepts, OR a call that implies one.
  # `--request=PUT`, `-X"PUT"`, `--method PUT` and a bare `-d` (curl sends POST) each
  # walked past an earlier, narrower test — the same class of hole as #483 itself.
  # A computed verb (`-X $M`) cannot be decided statically: refuse in the Jack project rather
  # than allow, which is the same rule already applied to a computed project ref.
  if verb_computed "$1" && [ "$jack_any" = "1" ]; then
    deny "by-jack guard: the HTTP verb in this merge/auto-merge call is computed (\$VAR or \$( )), so it cannot be verified. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
  fi

  # `glab mr merge` carries no HTTP verb — the subcommand IS the write — so it passes the
  # verb test by being one. Everything else must show a write verb or a body flag.
  if [ "$glab_merge" = "1" ]; then
    # A `glab mr merge|approve` aimed at the Jack project (or at the remote, with no -R).
    # There is no /projects/ URL and often no iid, so this is decided here rather than by the
    # label read: the subcommand itself is the mutation.
    deny "by-jack guard: \`glab mr merge/approve\` targets the Jack project (\`-R\` names it, or no \`-R\` means the current remote, which is Jack's). Only the supervisor merges Jack's MRs."
  fi

  looks_write "$1" || return 0

  # --- #486: creating an MR is a write that merges nothing -------------------
  # A write to the `merge_requests` COLLECTION creates an MR; it names no MR id, so it used
  # to fall into the fail-closed "could not resolve the MR id" arm and every creation in the
  # Jack project was refused. It is allowed here BECAUSE it merges nothing — but two creates
  # are still mutations of the auto-merge rule: one that carries `merge_when_pipeline_succeeds`
  # (in any case or spelling, since `dec` is decoded twice and lowercased) arms auto-merge on
  # the MR it creates, and one whose body comes from a file (`-d @f`, `--json @f`, `-F x=@f`)
  # hides whether that field is present, so it cannot be verified and fails closed.
  if [ "$mr_create" = "1" ]; then
    if [ "$jack_any" = "1" ] || [ "$dynamic" = "1" ]; then
      if [ "$mwps" = "1" ]; then
        deny "by-jack guard: this \`merge_requests\` create carries \`merge_when_pipeline_succeeds\`, which arms auto-merge on the MR it creates. Only the supervisor arms auto-merge on Jack's MRs."
      fi
      if [ "$body_file" = "1" ]; then
        deny "by-jack guard: this \`merge_requests\` create reads its body from a file (\`@FILE\`), so whether it arms auto-merge cannot be verified. Refusing (fail-closed). Only the supervisor arms auto-merge on Jack's MRs."
      fi
    fi
    return 0
  fi

  # A ref the guard cannot resolve statically (`$P`, `$(…)`, `<file`) must fail closed in the
  # Jack project: allowing it because the guard could not read it is the bypass, not a pass.
  if [ "$dynamic" = "1" ]; then
    deny "by-jack guard: the project reference in this merge/auto-merge call is computed (\$VAR or \$( )), so it cannot be verified against the Jack project. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
  fi

  if [ -z "$iid" ] || [ -z "$ref" ]; then
    # A merge/merge-train mutation we cannot pin to an MR. Refuse only in the Jack project,
    # decided from the same decoded analysis so the arms cannot drift apart.
    if [ "$jack_any" = "1" ]; then
      deny "by-jack guard: could not resolve the MR id from this merge/auto-merge call in the Jack project. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
    fi
    return 0
  fi

  # A merge aimed at a Jack MR that is not the primary match: the label read below would judge
  # the first URL's project and could allow the command while curl also merges the Jack one.
  if [ -n "$jack_iids" ]; then
    case ",$jack_iids," in
      *",$iid,"*) : ;;   # the primary MR is itself the Jack MR — handled by the label rule
      *) deny "by-jack guard: this command targets Jack MR(s) !$(printf '%s' "$jack_iids" | tr ',' ' ') in addition to its primary target; only the supervisor merges Jack's MRs. Refusing." ;;
    esac
  fi

  # --- Read the MR's labels --------------------------------------------------
  # The URL-encoded ref is used so every spelling of the project reaches the same MR.
  local cred line rest userpass host tok cfg body labels
  cred="$HOME/.git-credentials"
  line="$(grep -m1 'gl-dcnf-rwn' "$cred" 2>/dev/null || true)"
  if [ -z "$line" ]; then
    is_jack "$ref" && deny "by-jack guard: no GitLab credential to verify MR !$iid labels. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
    return 0
  fi
  rest="${line#*://}"; userpass="${rest%@*}"; host="${rest#*@}"; tok="${userpass#*:}"
  cfg="$(mktemp)"; chmod 600 "$cfg"
  printf 'header = "PRIVATE-TOKEN: %s"\n' "$tok" > "$cfg"

  body="$(curl -sk --max-time 10 -K "$cfg" "https://$host/api/v4/projects/$enc/merge_requests/$iid" 2>/dev/null)"
  # Remove the token file as soon as the read is done: the trap form used to leave it for
  # process exit, and a multi-segment command would overwrite the trap and strand earlier
  # credential files on disk.
  rm -f "$cfg"

  labels="$(printf '%s' "$body" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
    names = d.get("labels") or []
    print(",".join(names) if names else "__NONE__")
except Exception:
    print("__UNRESOLVED__")
' 2>/dev/null)"

  if [ -z "$labels" ] || [ "$labels" = "__UNRESOLVED__" ]; then
    is_jack "$ref" && deny "by-jack guard: could not read labels for MR !$iid (API error). Refusing (fail-closed). Only the supervisor merges Jack's MRs."
    return 0
  fi

  if printf '%s' "$labels" | tr ',' '\n' | grep -Fxq 'by-jack'; then
    deny "MR !$iid is labelled by-jack. Operator rule: only the supervisor reviews and merges Jack's MRs — lanes must not merge or arm auto-merge (MWPS) on them, even on green. This call was blocked before execution."
  fi

  return 0
}

# Every match runs on SHELL-NORMALISED text, per segment: the shell removes quotes,
# resolves $'...' escapes and consumes backslashes before curl sees a command, so a guard
# that matched raw text would be walked around by `-X"PUT"` or `dreamteam%2F\jack`.
#
# #496: each segment arrives as `full<TAB>command-only` (see segments()). The FULL view is
# kept for `cross_var_url` below, which looks for an assigned Jack merge URL and so must see
# text a data-only writer merely quotes — narrowing it there would be a bypass, not a fix.
# WHAT IS JUDGED is the command-only view, plus any heredoc body that is an argument of a
# real command (attached to the full view). Both views pass through the same normalisation
# the shell applies, so a quoted `-X"PUT"` is still `-X PUT` in either.
segs=()
while IFS= read -r -d $'\x1e' seg; do
  case "$seg" in *[![:space:]]*) ;; *) continue ;; esac
  full="${seg%%$'\x1f'*}"
  rest="${seg#*$'\x1f'}"
  cmdonly="${rest%%$'\x1f'*}"
  bodies="${rest#*$'\x1f'}"
  judged="$cmdonly"
  if [ "$bodies" != "$rest" ] && [ -n "$bodies" ]; then
    judged="$cmdonly"$'\x1d'"$bodies"
  fi
  case "$judged" in *[![:space:]]*) ;; *) continue ;; esac
  norm="$(normalize "$judged")"
  segs+=("$(normalize "$full")")
  judge_segment "$norm"
done <<< "$(segments "$cmd")"

if [ "${#segs[@]}" -gt 0 ] && cross_var_url "${segs[@]}"; then
  deny "by-jack guard: a variable assigned in this command names a Jack merge URL, and a write-shaped command in the same call passes a variable as its URL — the project reference is computed and cannot be resolved per-command. Refusing (fail-closed). Only the supervisor merges Jack's MRs."
fi

exit 0
