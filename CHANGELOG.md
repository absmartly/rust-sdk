# Changelog

All notable changes to this crate are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the crate follows
semantic versioning (under 0.x, a minor bump is a breaking release).

## [Unreleased]

## [0.3.1] - Unreleased

Context fetches are now compressed. Affects every user of `Client`: the
`GET {endpoint}/context`, on create and on refresh, asks for a gzip or
Brotli body and decodes it. A smaller response is downloaded when the
server compresses. A response without `Content-Encoding` loads as before,
and there are no public API changes.

### Changed

- The context `GET` sends `Accept-Encoding: gzip, br`. This matches the
  JavaScript SDK, whose `fetch` asks for gzip (and for br over https).
- The SDK's HTTP client no longer decompresses responses on its own, even
  when an application turns on reqwest's `gzip`, `brotli`, `deflate` or
  `zstd` features. Cargo also turns those features on for the SDK's
  reqwest. Before, that made the SDK's client advertise and decode those
  codings automatically. Now the client sets `no_gzip`, `no_brotli`,
  `no_deflate` and `no_zstd`, and the SDK decodes the context body itself.
  This affects only applications that turn on those reqwest features:
  - Their publish `PUT` no longer sends the `Accept-Encoding` header that
    reqwest added. The publish response is not read.
  - A context response encoded with `deflate` or `zstd` no longer loads,
    because the SDK asks only for gzip and br. No collector or proxy is
    known to send either coding unasked.

  Without those features, the publish `PUT` is unchanged.

### Fixed

- A context response with `Content-Encoding: gzip` (from a server or proxy
  that compressed it unasked) failed context creation with
  `HttpError` (`error decoding response body`). gzip (`x-gzip`) and br
  bodies are now decoded. The body is parsed as received, as in 0.3.0,
  when it:
  - cannot be decoded as labelled;
  - is a br stream with bytes after it, or one that ends early;
  - has another coding;
  - would decode to more than 64 MB, the Java SDK's limit.

  Such a body loads if it is plain JSON, and otherwise fails with that same
  error.

### Dependencies

- `flate2` decodes gzip, and `brotli-decompressor` (decoder only) decodes
  br. flate2 1.0.12 or later is required, the first version whose default
  backend is the pure-Rust `miniz_oxide`. `http` was already in the build
  through reqwest. All are pure Rust, with no system library or C build,
  and the minimum Rust version is unchanged. Together they add 8 small
  crates to the build.
- reqwest's minimum version rises from 0.12.0 to 0.12.4, the first release
  with `no_zstd`. It has the same minimum Rust version (1.63).
- reqwest's own `gzip`/`brotli` features are deliberately not enabled.
  Cargo unifies features across a build, so enabling them would also
  change the reqwest clients of any application that uses this crate.

## [0.3.0] - 2026-12-01

Adds switchback experiments (#12), matching java-sdk 1.10.0 and
javascript-sdk 1.14.1. Experiments that are not switchbacks are assigned,
exposed and published exactly as in 0.2.0. Also fixes the hardcoded
`X-Application-Version` header (see Fixed).

### Added

- Switchback experiments, as in java-sdk (`SWITCHBACK.md`): an experiment
  with `randomizationType: "switchback"` is served per cluster and period.
  The first unit, in `switchbackClusters` order, whose attribute path gives a
  value serves it, and that raw value (a non-empty string, or an integer as
  its decimal text; never a float such as `3.0`) is the cluster key. The
  variant is the platform's balanced-block draw for the period, pinned by its
  golden vectors. Ineligible clusters give variant 0 with no exposure unless
  overridden. Before `switchbackStartAt`, or with an unservable schedule,
  there is no draw: overrides, assignment rules, strict audiences and full-on
  still apply, and otherwise the result is variant 0 with no exposure.
  Overrides, assignment rules, strict audiences, full-on, traffic and custom
  assignments keep their unit-experiment exposure flags; holdouts never apply
  to a switchback. Repeated reads of a period's cached assignment are exposed
  once; a rebuild in the same period (a refresh or a custom assignment that
  changes its inputs) can expose it again, as for unit experiments. A
  same-period refresh that changes the number of variants draws a scheduled
  period again, so it never serves an arm the experiment no longer has; a
  period won by an assignment rule is rechecked instead, and keeps its
  variant and exposure while the rule still selects that arm. An override
  keeps its variant, as for unit experiments. The
  exposure is stamped with the time that chose the period (or, when a cluster
  attribute changed since the period's cluster was read, with the time it was
  read, so the Collector re-resolves the same cluster). On a shared variable
  key a switchback competes like any other candidate (see 0.2.0's shared
  variable key fix). The publish payload has no new fields.
- `ExperimentData` reads the switchback fields: `randomization_type`,
  `switchback_clusters`, `switchback_cluster_values`, `switchback_start_at`,
  `switchback_period_ms`, `switchback_carryover_duration_ms`,
  `switchback_burn_in_duration_ms`, `switchback_burn_out_duration_ms`,
  `switchback_design_type` and `switchback_estimand`, all `Option`s that
  default to `None` when absent from JSON. `ExperimentData` now implements
  `Default`. The `switchbackClusters` order is kept when the data is decoded
  from JSON text or bytes (including the `Client` fetch); through a
  `serde_json::Value` it is the `Value`'s own order (sorted keys, unless a
  dependency enables serde_json's `preserve_order`).
- `absmartly::switchback` with the platform's switchback draw:
  `assign_switchback`, `base_hash` and `fisher_yates_permutation`.
- `ClientBuilder::application_version`, sent as `X-Application-Version`
  (see Fixed).

### Changed

- **Switchback experiments follow their schedule.** 0.2.0 ignored the
  switchback fields and gave such an experiment a sticky unit assignment on
  its `unitType`. 0.3.0 serves the cluster's schedule, so units in a running
  switchback can change variant each period and are exposed once per period.
  Payloads without switchbacks are unaffected.
- The `ready` and `refresh` event-logger data (the context data as JSON)
  now carries `randomizationType` and the `switchback*` fields when the
  Collector sends them; 0.2.0 dropped those unknown fields. A logger that
  snapshots that data sees the new keys.

### Fixed

- `X-Application-Version` was always sent as `0`, with no way to set it, so
  every request was attributed to application version 0. **Affected:**
  every 0.1.0 and 0.2.0 user whose Collector reports or filters by
  application version. `ClientBuilder::application_version("1042")` now sets
  it, validated as in the Java and JavaScript SDKs: a whole number of 1 to
  18 digits (whitespace trimmed as JavaScript's `trim` does) is sent as
  given, anything else (such as `"2.4.1"`) as `0`. It applies to the
  context fetch, the fetch-based `refresh()`, the context's publisher and
  `Client::publish`. Clients that do not set it still send `0`,
  as before. `Client::from_config` has no version option, because adding a
  field to `Config` would break `Config { .. }` literals.

### Breaking

- **BREAKING (source):** `ExperimentData` gained ten public fields
  (`randomization_type`, `switchback_clusters`, `switchback_cluster_values`,
  `switchback_start_at`, `switchback_period_ms`,
  `switchback_carryover_duration_ms`, `switchback_burn_in_duration_ms`,
  `switchback_burn_out_duration_ms`, `switchback_design_type`,
  `switchback_estimand`). This is the only source break in 0.3.0: JSON
  decoding, the wire format and every other public type and method are
  unchanged.

### Migrating from 0.2.0

1. Update the dependency to `absmartly-sdk = "0.3"`.
2. Code that builds `ExperimentData` with an exhaustive struct literal must
   set the new fields. `ExperimentData` now implements `Default`, so end the
   literal with `..Default::default()`:

   ```rust
   let experiment = ExperimentData {
       id: 1,
       name: "exp_test".into(),
       unit_type: Some("session_id".into()),
       // ...the fields you set in 0.2.0...
       ..Default::default() // the switchback fields default to None
   };
   ```

3. An exhaustive destructuring pattern needs `..`:

   ```rust
   let ExperimentData { id, name, unit_type, .. } = &experiment;
   ```

4. Code that decodes `ContextData` from JSON needs no change: the new fields
   default to `None` when absent.

### Caller constraints

- Changing a cluster attribute mid-period, before the period is exposed, is
  unsupported: set cluster attributes before a period's first read; a change
  takes effect from the next period.

### Performance

Measured against 0.2.0 on 20 unit experiments, with and without one
switchback in the same payload (release build, interleaved runs on a
pinned core; two independent measurements):

- Warmed `treatment`, `peek`, `variable_value` and `peek_variable_value` of
  unit experiments are within about 2% of 0.2.0 either way (between 4%
  faster and 2% slower, depending on the experiment and the run) whether or
  not the payload has a switchback, and do not allocate. A unit read beside
  a switchback tells the two apart from the index lookup it already makes.
- The first assignment of an experiment is 3 to 5% faster (the installed
  experiment data is shared instead of copied per assignment).
- `Context::new` is within 1% of 0.2.0 for payloads without switchbacks,
  and 2 to 4% slower when a switchback is present (its cluster paths and
  schedule are parsed once on install).
- `ExperimentData` is 200 bytes larger, so cloning `ContextData` costs about
  3% more.

## [0.2.0] - 2026-11-27

Covers every change since 0.1.0: the crate rename (#7), assignment and split
rules, semver operators, system attributes and the versioned X-Agent (#9,
#10), holdouts (#11), and the shared variable key winner and override
refresh fixes (#13).

### Added

- Assignment rules: an experiment's `assignmentRules` are evaluated in order
  and the first matching rule decides the variant. `assign` gives a fixed
  variant, and `split` randomizes the unit over its own percentages. A
  matching rule wins over the audience, traffic and custom assignments.
  `set_override()` still wins over every rule.
- `semver_eq`, `semver_gt`, `semver_gte`, `semver_lt` and `semver_lte`
  operators for audiences and rule conditions, ordered as in javascript-sdk
  (UTF-16 order for pre-release identifiers; numbers converted like JS,
  including `1e+21`).
- `SDK_NAME`, `SDK_VERSION` and `SDK_AGENT` constants.
- Holdouts, as in javascript-sdk: `ContextData.holdouts` and
  `ExperimentData.holdout_ids` are read, and a unit that a covering holdout
  holds out gets variant 0 and control variables, with no exposure for the
  experiment. Every covering holdout queues its own exposure once per
  context and unit type. A three-arm holdout's arm 1 holds units out of non-full-on
  experiments only; the number of arms comes from the holdout's `split`.
  `set_override()` and a matching assignment rule win over a holdout.
  Holdout support itself does not change how payloads without holdouts
  assign or publish (exposures still gain `ruleOverride`; see Changed).

### Migrating from 0.1.0

0.2.0 is a breaking release (a minor bump under 0.x semver). Every item
below is listed against the published 0.1.0 crate.

1. Update the dependency to `absmartly-sdk = "0.2"` and change imports from
   `absmartly_sdk::...` to `absmartly::...`.
2. Replace `SDK`/`SDKOptions` with `Client` (`Client::builder()`,
   `Client::new(endpoint, api_key, application, environment)` or
   `Client::from_config(Config)`), and create contexts with
   `Client::create_context_with` or the async `Client::create_context`.
   Match on `absmartly::Error` for client errors.
3. Handle the `Result` now returned by `peek`, `treatment`,
   `variable_value`, `peek_variable_value`, `variable_keys`, the custom-field
   readers, `experiments`, `data`, `publish`, `finalize` and `set_override`.
4. Pass unit values as anything `Into<serde_json::Value>`; `get_unit` and
   `get_units` return `Value`s.
5. Replace `refresh(data)` with `refresh_with(data)`; `refresh()` now
   fetches with the configured data fetcher.
6. Add `..Default::default()` to `ContextOptions` literals, and the new
   fields (or `..`) to exhaustive `ExperimentData`, `ContextData` and
   `Exposure` literals or patterns.
7. Rewrite needle-first `in` audiences as `[haystack, needle]`, and review
   strict audiences that use `eq … null`, an empty `or`, or that filter on
   `application`/`environment` (see Breaking).
8. Make sure `track` properties are a JSON object or null, and update code
   that matches the old `ABSmartly` error text.
9. If dashboards filter on the `agent` column, add the versioned
   `absmartly-rust-sdk/<version>` value.

### Breaking

- Audiences and rule conditions always see the client's `application` and
  `environment`. Only non-empty values are used, and a user attribute with
  the same name overrides them. They are not added to the publish payload,
  and no `app_version` is injected. **This can change assignment** for
  strict-audience experiments that filter on `application` or `environment`:
  before 0.2.0 they fell back to variant 0 unless a user attribute of the
  same name matched the audience.
- **This can change assignment** for payloads that already carry
  `holdouts` and `holdoutIds`: 0.1.0 ignored them, while 0.2.0 gives a
  held-out unit variant 0 and control variables and queues the holdout
  exposures. Payloads without holdouts are unaffected.
- **BREAKING (source):** `ExperimentData` gained `assignment_rules: String` and
  `Exposure` gained `rule_override: bool`. JSON without them still
  deserializes (they default to `""` and `false`), but exhaustive struct
  literals must set them, for example by adding `assignment_rules: String::new()`
  and `rule_override: false`. `ContextData` gained `holdouts` and
  `ExperimentData` gained `holdout_ids` and `holdout_type` the same way
  (`holdouts: vec![]`, `holdout_ids: vec![]`, `holdout_type: None`);
  exhaustive destructuring patterns need `..`.
  `Assignment` is unchanged.
- **BREAKING:** the crate is imported as `absmartly` instead of
  `absmartly_sdk` (the package is still `absmartly-sdk`).
- **BREAKING:** `SDK` and `SDKOptions` were removed, with `SDK::new` and
  `SDK::create_context_with`. Build a `Client` with `Client::builder()`,
  `Client::new(endpoint, api_key, application, environment)` or
  `Client::from_config(Config)`, and create contexts with
  `Client::create_context_with` or the async `Client::create_context`.
  Client errors are `absmartly::Error`, which includes `HttpStatus(u16)`.
- **BREAKING:** `Context` methods that used to return a bare value now return
  `Result<_, String>`, so they can report a context that is not ready or is
  finalized: `peek`, `treatment`, `variable_value`, `peek_variable_value`,
  `variable_keys`, `custom_field_value`, `custom_field_value_type`,
  `custom_field_keys`, `experiments`, `data`, `publish`, `finalize` and
  `set_override`.
- **BREAKING:** unit values are `serde_json::Value`: `set_unit` takes
  `impl Into<Value>`, `get_unit` returns `Option<&Value>` and `get_units`
  returns `&HashMap<String, Value>`.
- **BREAKING:** `Context::refresh()` takes no argument and fetches. Use
  `refresh_with(data)` to apply data you already have. Unlike 0.1.0, a
  refresh keeps the assignments that are still valid.
- **BREAKING:** `ContextOptions` gained `event_logger`; build it with
  `..Default::default()`.
- **BREAKING:** the `in` operator takes the list first, `[haystack, needle]`,
  as in javascript-sdk. Audiences written needle-first must be updated.
- **BREAKING (behaviour):** audience and rule operators now follow
  javascript-sdk, which **can change assignment** for strict-audience
  experiments:
  - A comparison (`eq`, `gt`, `gte`, `lt`, `lte`, `match`, `in`) with a null
    operand is null (falsy). In 0.1.0, `eq(null, null)` was true, so an
    audience that tests for a missing attribute with `eq … null` no longer
    matches, and `not(eq … null)` now does.
  - An empty `or` is true (it was false).
  - `var` accepts the `{"path": ...}` form (it was always null).
  - `in` converts the needle: a string haystack matches a number
    (`in("a1b", 1)`), and array items match by comparison (`in([1], "1")`)
    instead of deep equality.
  - A binary operator given a non-array or fewer than two operands returns
    null instead of false, and one given more than two compares the first
    two instead of returning false.
- **BREAKING (behaviour):** `track` returns
  `Err("Goal '<name>' properties must be of type object.")` and records
  nothing when the properties are not an object or null, as in
  javascript-sdk. 0.1.0 recorded the goal without properties and returned
  `Ok`, so a call such as `track("purchase", 5)` now loses the goal, or
  panics if the result is unwrapped.
- **BREAKING (error text):** context errors spell the brand `ABsmartly` (for
  example `"ABsmartly Context is finalized."`). 0.1.0 used `ABSmartly`, so
  update code that matches on the error text.

### Changed

- An exposure is queued before the event logger receives it, as in
  javascript-sdk, so `pending()` read inside an `exposure` callback already
  counts it, and a panicking logger no longer loses the exposure. When one
  call queues an experiment's exposure and its holdouts' exposures, all of
  them are queued before the first callback, so `pending()` in that
  callback already counts every one (javascript-sdk counts them one at a
  time). `variable_value()` is the exception: it queues/logs the checked
  candidates' holdouts before queuing/logging the winner's own exposure,
  so the first holdout callback does not yet count the winner in
  `pending()`. For variable reads this also changes the exposure order
  to holdouts before winner, matching Java; other calls retain their
  previous exposure order.
- A panicking event logger on a holdout exposure during `variable_value()`
  is resumed only after the candidates checked for the key have queued their
  holdouts' exposures, and before the winning experiment is exposed. A panic
  in the winner's own exposure callback propagates as before, after that
  exposure is queued.
- `variable_value()` exposes only the experiment that decides the key, and
  no longer one the unit is not in; see Fixed (shared variable keys).
- Every exposure, in the publish payload and the event logger's `exposure`
  event, now carries `ruleOverride` (`false` unless a rule decided the
  variant), so the backend can exclude rule-assigned exposures from analysis.
- The event logger also receives `ready` when a context becomes ready, and
  `error` with `{"message": ...}` when a context fails to load, `refresh()`
  has no fetcher or its fetch fails, `refresh_with` is called on a context
  that is not ready, finalizing or finalized, the publisher returns an error
  from `publish()`, `finalize()` or `close()`, or one of those calls on a
  failed context discards its pending events (it still returns `Ok`). A `publish()` or `refresh()` rejected by the readiness check
  returns `Err` without an event.
  `become_failed()` emits `error` with no data. 0.1.0 emitted neither event.
- The `X-Agent` header is now `absmartly-rust-sdk/<version>`. A configured
  `agent` is still sent as `User-Agent`.

### Fixed

- Shared variable keys: when two or more experiments define the same
  variable key, `variable_value()` queued an exposure for every experiment
  it checked on the way to a value, including ones the unit was not in
  (strict audience mismatch, missing unit) and ones that lost. Users were
  recorded in experiments they never saw. The wrong experiment could also
  win: candidates were checked in data order, not by id, and when the
  winner's variant did not define the key the next experiment's value was
  used instead, so which arm the unit got decided which experiment it
  landed in. This affects anyone running two or more experiments that
  share a variable key. The rule is now the same as java-sdk: the
  candidates are the experiments that define the key in any variant,
  ordered by experiment id; the first one the unit is in (assigned,
  overridden or set by an assignment rule) wins; failing that, the first
  held-out candidate gives its control value; otherwise the caller's
  default is returned. If the winner's variant lacks the key, the default
  is returned. Only the winner is exposed (candidates checked before it
  still queue their holdouts' exposures, as in java-sdk), and
  `peek_variable_value()` exposes nothing. `variable_keys()` lists each
  key's experiments once, in id order.
  This also changes keys that only one experiment defines: `variable_value()`
  no longer queues an exposure for an experiment the unit is not in (a strict
  audience mismatch, or a missing unit), and returns the caller's default.
  Before, such a read published an exposure with `assigned: false`. Nothing
  needs to change in calling code; `treatment()` still exposes such an
  experiment when it is called directly.
- Overrides: a cached override is rebuilt when a refresh adds its
  experiment or changes the experiment's id or unit type. Before, an
  override set while its experiment was absent from the data kept id `0`
  and no variables after a refresh added the experiment, so
  `variable_value()` returned the caller's default and published an
  exposure with id `0`. Now the next read uses the experiment's current id,
  unit type and variables, and queues one exposure with them, even if the
  stale override was already exposed. Only contexts that use overrides are
  affected. javascript-sdk and java-sdk do not rebuild overrides this way.

## [0.1.0]

- Initial release.
