# #366: vitals judge-off-host probed `/v1/judge` on the main route

## Observed

With no `JACK_JUDGE_URL` set and a base URL configured, `judge_config_with`
(`crates/jack-dynmem/src/judge.rs:194`) resolves the judge onto the **main route**: the session's
own gateway at `JACK_BASE_URL`. The live judge path checks `cfg.main_route` and posts to
`{url}/v1/messages` with `main_route_request_body` (a forced-tool Messages request), never to
`/v1/judge` (`crates/jack-dynmem/src/judge.rs:514`).

`check_judge` in `crates/jack-cli/src/vitals.rs::check_judge` did not consult `cfg.main_route`: it
unconditionally built `format!("{}/v1/judge", cfg.url)` and posted `judge_request_body`. On a
gateway that serves only `/v1/messages`, that probe returned HTTP 404 and `jack vitals` printed
`FAIL judge-off-host: judge at http://172.30.40.9:9510/v1/judge answered HTTP 404`, with the fix
line `point JACK_JUDGE_URL at the GPU host` — advice that would *disable* the main-route judge the
operator had chosen.

## Fix

`check_judge` now branches on `cfg.main_route`:

* `cfg.main_route` true: probe `{cfg.url}{MAIN_ROUTE_PATH}` with `main_route_request_body`, and on
  2xx report `PASS` with `judge rides the main route (<model>) at <url>`. Sharing Jack's host is not
  a fault here (the judge *is* the session's gateway), so the co-location WARN is not emitted. On
  failure the observed fix line names the gateway and `JACK_MODEL`, never `JACK_JUDGE_URL`.
* `cfg.main_route` false: unchanged — `{cfg.url}/v1/judge` with `judge_request_body`, loopback
  WARN, and the static `point JACK_JUDGE_URL` fix.

The auth header (`Authorization: Bearer <key>`) is sent when `cfg.api_key` is set, so a keyed
gateway is probed as the live path probes it.

## Verified

Jetson (`one-at-a-time`, touched tests only, `--features live-transport`):
`a_main_route_judge_passes_on_messages_and_never_probes_v1_judge` (gateway stub serves
`/v1/messages`, 404s `/v1/judge`) gives PASS naming the model and never emits `/v1/judge`;
`a_named_judge_url_that_404s_still_fails` keeps the named-judge arm a FAIL.
