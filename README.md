# ABsmartly Rust SDK

[![Crates.io](https://img.shields.io/crates/v/absmartly-sdk.svg)](https://crates.io/crates/absmartly-sdk)
[![Documentation](https://docs.rs/absmartly-sdk/badge.svg)](https://docs.rs/absmartly-sdk)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

A Rust SDK for [ABsmartly](https://www.absmartly.com) - A/B testing and feature flagging platform.

## Compatibility

**0.3.0 adds switchback experiments** (see [Switchback Experiments](#switchback-experiments)) on top of 0.2.0. Experiments that are not switchbacks are assigned, exposed and published exactly as in 0.2.0, and every 0.2.0 method keeps its signature. A switchback experiment, which 0.2.0 served as a sticky unit experiment, now follows its cluster's schedule. **The one source break:** `ExperimentData` gained ten public fields (`randomization_type` and nine `switchback_*` fields), all `Option`s defaulting to `None` when absent from JSON, and implements `Default`. An exhaustive `ExperimentData { .. }` literal written against 0.2.0 must end with `..Default::default()`, and an exhaustive pattern needs `..`; JSON decoding is unaffected. See the CHANGELOG's *Migrating from 0.2.0*.

**0.2.0 is a breaking release** (minor bump under 0.x semver): `ContextOptions` gained an `event_logger` field (construct it with `..Default::default()`), and `Context::refresh()` is now the fetch-based refresh (use `refresh_with(data)` to apply data you already have). The crate is now imported as `absmartly` (the package is still `absmartly-sdk`). 0.1.0's `SDK`/`SDKOptions` are replaced by `Client` (`Client::builder()`, `Client::new(..)` or `Client::from_config(Config)`), and contexts come from `Client::create_context_with` or the async `Client::create_context`. `peek`, `treatment`, `variable_value`, `peek_variable_value`, `publish`, `finalize`, `set_override` and the other `Context` readers now return `Result`. Unit values are `serde_json::Value` (`set_unit` takes `impl Into<Value>`, `get_unit` returns `Option<&Value>`). `set_event_logger(Box<..>)` is unchanged from 0.1, and `refresh_with(data)` returns `()` like 0.1's `refresh(data)` (`try_refresh_with` returns the error instead). The `in` operator now takes the list first, `[haystack, needle]`, as in the JavaScript SDK; audiences written needle-first must be updated. Audience operators also follow the JavaScript SDK for null operands (`eq(null, null)` is now null, not true), an empty `or` (true), `var {"path": ...}` and `in` type conversion, which can change assignment for strict audiences that test for a missing attribute with `eq … null`. `track` now returns an error, and records nothing, when its properties are not an object or null (0.1.0 recorded the goal without them). Context errors now spell the brand `ABsmartly` (0.1.0 used `ABSmartly`). `Error` has an `HttpStatus(u16)` variant for final non-success responses that are not 4xx/5xx (such as a 304).

Audiences now always evaluate against the client's `application` and `environment` names, with no opt-in. The SDK seeds the attribute map used for audience evaluation with `application` (the application name) and `environment` (the environment name, exactly as configured on the client), then overlays any user-set attributes on top, so a `context.set_attribute("environment", ...)` of the same name always wins — including one set after the context is created, which invalidates the cached assignment and re-evaluates it. Empty names are skipped (the key is simply absent). Nothing extra is published: the collector already attaches `application`/`environment` to every exposure server-side, so the publish payload is unchanged. There is no `app_version`/`application_version` attribute in audience evaluation.

**This changes assignment for running experiments.** A unit whose experiment has Audience enforced (`audienceStrict`) and an `environment` or `application` condition currently gets variant 0, because the SDK never supplied those attributes, so the condition never matched. After upgrading, that unit is randomised normally. Those experiments are broken today; this fixes them, but the assignment they produce will change.

Custom assignment rules are applied: an experiment's `assignmentRules` are evaluated in order and the first matching rule wins over the audience, traffic allocation and custom assignments (`set_override()` still wins over every rule). See [Assignment Rules](#assignment-rules). Audiences and rule conditions also gained the `semver_eq`, `semver_gt`, `semver_gte`, `semver_lt` and `semver_lte` operators. The `X-Agent` header is now `absmartly-rust-sdk/<version>` (exported as `absmartly::SDK_AGENT`) instead of the configured agent; a configured `agent` is still sent as `User-Agent`. `Exposure` gained `rule_override` and `ExperimentData` gained `assignment_rules` (both wire fields, defaulted when absent from JSON), so code building these two structs literally must set them; `Assignment` is unchanged. Holdouts are resolved (see [Holdouts](#holdouts)): `ContextData` gained `holdouts` and `ExperimentData` gained `holdout_ids` and `holdout_type`, also defaulted when absent from JSON, so literal `ContextData { .. }` and `ExperimentData { .. }` must set them too (`holdouts: vec![]`, `holdout_ids: vec![]`, `holdout_type: None`), and exhaustive destructuring patterns need `..`. See the [CHANGELOG](CHANGELOG.md).

The ABsmartly Rust SDK is compatible with Rust 2021 edition and later. It uses async/await with [tokio](https://tokio.rs/) for network operations and provides a synchronous interface for variant assignment and goal tracking.

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
absmartly-sdk = "0.3"
```

## Getting Started

Please follow the [installation](#installation) instructions before trying the following code.

### Initialization

This example assumes an API Key, an Application, and an Environment have been created in the ABsmartly web console.

#### Recommended: Builder Pattern

```rust
use absmartly::Client;

let client = Client::builder()
    .endpoint("https://your-company.absmartly.io/v1")
    .api_key("YOUR-API-KEY")
    .application("website")
    .environment("development")
    .build()?;
```

#### With Optional Parameters

```rust
use absmartly::Client;

let client = Client::builder()
    .endpoint("https://your-company.absmartly.io/v1")
    .api_key("YOUR-API-KEY")
    .application("website")
    .environment("development")
    .timeout(5000)      // connection timeout in milliseconds
    .retries(3)         // max retry attempts
    .agent("my-agent")  // custom user agent string
    .application_version("1042") // sent as X-Application-Version
    .build()?;
```

`application_version` sets the `X-Application-Version` header, as in the Java and JavaScript SDKs. The Collector reads it as a whole number, so only a value of 1 to 18 digits (surrounding whitespace is trimmed) is sent as given; anything else, such as `"2.4.1"`, is sent as `0`, which is also the value when no version is set. It is a builder option only: `Config` keeps its 0.2.0 fields, so `Client::from_config` sends `0`.

`accept_compressed(true)` (off by default) asks for a gzip- or Brotli-compressed context. The context fetch then sends `Accept-Encoding: gzip, br` and the SDK decodes the response; each coding it decodes may produce at most 64 MiB. That header replaces the list reqwest would send on its own, so an endpoint that serves only deflate or zstd may refuse the request; a response with another coding, or a malformed one, fails. One exception: if the application enables reqwest's `zstd` feature, reqwest itself decodes a zstd response before the SDK sees it (reqwest 0.12.0 cannot turn that off), so neither the SDK's checks nor its limit apply to it. With the option off, requests and responses are handled as in 0.3.0. It is a builder option only.

#### Positional Parameters

```rust
use absmartly::Client;

let client = Client::new(
    "https://your-company.absmartly.io/v1",
    "YOUR-API-KEY",
    "website",
    "development",
)?;
```

**SDK Options**

| Config                  | Type                              | Required? |   Default   | Description                                                                                                                                                                   |
| :---------------------- | :-------------------------------- | :-------: | :---------: | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| endpoint                | `String`                          |  &#9989;  | `""`        | The URL to your API endpoint. Most commonly `"https://your-company.absmartly.io/v1"`                                                                                          |
| api_key                 | `String`                          |  &#9989;  | `""`        | Your API key which can be found on the Web Console.                                                                                                                           |
| environment             | `String`                          |  &#9989;  | `""`        | The environment of the platform where the SDK is installed. Environments are created on the Web Console and should match the available environments in your infrastructure.   |
| application             | `String`                          |  &#9989;  | `""`        | The name of the application where the SDK is installed. Applications are created on the Web Console and should match the applications where your experiments will be running. |
| retries                 | `u32`                             |  &#10060; | `5`         | Number of retry attempts for failed HTTP requests                                                                                                                             |
| timeout_ms              | `u64`                             |  &#10060; | `3000`      | Connection timeout in milliseconds                                                                                                                                            |
| agent                   | `Option<String>`                  |  &#10060; | `None`      | Custom `User-Agent` string. The `X-Agent` header is always `absmartly-rust-sdk/<version>`                                                                                     |
| accept_compressed       | `bool` (builder only)             |  &#10060; | `false`     | Ask for a gzip or Brotli context and decode it in the SDK (at most 64 MiB decoded). See above.                                                                                |

## Creating a New Context

### With Async Network Fetch

```rust
use absmartly::Client;

let client = Client::new(
    "https://your-company.absmartly.io/v1",
    "YOUR-API-KEY",
    "website",
    "development",
)?;

let units = [("session_id", "5ebf06d8cb5d8137290c4abb64155584fbdb64d8")];

let mut context = client.create_context(units, None).await?;
```

`create_context()` returns `Err` when the context data cannot be fetched. If you prefer a context in every case, use `create_context_or_failed()`. When the fetch fails, it returns a failed context: `is_failed()` is `true`, `ready_error()` holds the cause, and the event logger receives an `error` event. A failed context returns control variants and default values, and it discards its events on publish.

```rust
let context = client.create_context_or_failed(units, None).await;
if let Some(error) = context.ready_error() {
    eprintln!("ABsmartly context failed to load: {}", error);
}
```

### With Pre-fetched Data

When doing full-stack experimentation with ABsmartly, we recommend creating a context only once on the server-side. Creating a context involves a round-trip to the ABsmartly event collector. We can avoid repeating the round-trip on the client-side by sending the server-side data embedded in the first document.

```rust
use absmartly::{Client, ContextData};

let client = Client::new(
    "https://your-company.absmartly.io/v1",
    "YOUR-API-KEY",
    "website",
    "development",
)?;

let units = [("session_id", "5ebf06d8cb5d8137290c4abb64155584fbdb64d8")];

let context_data: ContextData = serde_json::from_str(&api_response)?;

let mut context = client.create_context_with(units, context_data, None);
assert!(context.is_ready());
```

### Refreshing the Context with Fresh Experiment Data

For long-running contexts, the context can be refreshed manually with updated experiment data:

```rust
let fresh_data: ContextData = serde_json::from_str(&api_response)?;

context.refresh_with(fresh_data);
```

### Setting Extra Units

You can add additional units to a context by calling the `set_unit()` method. This method may be used, for example, when a user logs in to your application, and you want to use the new unit type in the context.

**Note:** You cannot override an already set unit type as that would be a change of identity. In this case, you must create a new context instead.

```rust
context.set_unit("db_user_id", "1000013")?;

context.set_units([
    ("db_user_id", "1000013"),
    ("user_type", "premium"),
])?;
```

## Basic Usage

### Selecting a Treatment

```rust
let variant = context.treatment("exp_test_experiment");

if variant == 0 {
    // User is in control group (variant 0)
    println!("Control group");
} else {
    // User is in treatment group
    println!("Treatment group: variant {}", variant);
}
```

### Treatment Variables

Get configuration values from experiments. Variables allow you to configure different values for each variant.

```rust
let button_color = context.variable_value("button.color", "blue");
println!("Button color: {}", button_color);

let show_banner = context.variable_value("banner.show", false);
let max_items = context.variable_value("cart.max_items", 10);
```

### Peek at Treatment Variants

Although generally not recommended, it is sometimes necessary to peek at a treatment without triggering an exposure. The ABsmartly SDK provides a `peek()` method for that.

```rust
let variant = context.peek("exp_test_experiment");

if variant == 0 {
    // User is in control group (variant 0)
} else {
    // User is in treatment group
}
```

#### Peeking at Variables

```rust
let button_color = context.peek_variable_value("button.color", "red");
```

#### Shared Variable Keys

When several experiments define the same variable key, one experiment decides it. The candidates are the experiments whose variants define the key, in experiment id order, and the first one the unit is in (assigned, overridden or set by an assignment rule) wins. If none is, the first candidate whose holdout holds the unit out gives its control value; otherwise the default is returned. If the winning variant does not define the key, the default is returned rather than a later experiment's value. Only the winning experiment queues its own exposure (the holdouts covering the candidates checked before it still queue theirs), and `peek_variable_value()` exposes nothing.

### Overriding Treatment Variants

During development, for example, it is useful to force a treatment for an experiment. This can be achieved with the `set_override()` method. The `set_override()` and `set_overrides()` methods can be called before the context is ready.

```rust
context.set_override("exp_test_experiment", 1)?; // Force variant 1

context.set_overrides([
    ("exp_test_experiment", 1),
    ("exp_another_experiment", 0),
])?;
```

## Advanced

### Context Attributes

Attributes are used to pass meta-data about the user and/or the request. They can be used later in the Web Console to create segments or audiences. The `set_attribute()` method can be called before the context is ready. It accepts native Rust types directly:

```rust
context.set_attribute("user_agent", "Mozilla/5.0")?;
context.set_attribute("customer_age", "new_customer")?;
context.set_attribute("age", 25)?;
context.set_attribute("premium", true)?;

context.set_attributes([
    ("user_agent", "Mozilla/5.0"),
    ("customer_age", "new_customer"),
])?;
```

Audiences are also evaluated against the client's `application` and `environment` names; an attribute you set with the same name overrides them. Version attributes can be compared with the `semver_eq`, `semver_gt`, `semver_gte`, `semver_lt` and `semver_lte` operators, which ignore a leading `v` and build metadata and order pre-releases below their release (`1.0.0-rc.1` < `1.0.0` < `1.10.0`).

### Assignment Rules

Experiments can carry assignment rules, configured in the Web Console. They are evaluated in order, and the first rule whose environments include the client's environment and whose conditions match the context attributes decides the variant:

- an `assign` rule gives a fixed variant;
- a `split` rule randomizes the unit over its own percentages (for example `"20/80"`). Until the experiment's unit is set, it gives the full-on variant; setting the unit re-randomizes it unless that variant was already exposed.

A matching rule wins over the audience, traffic allocation and custom assignments, and its exposures are flagged `rule_override` so they can be excluded from analysis. `set_override()` still wins over every rule. If the first matching rule's variant is out of range, or its split does not have one percentage per variant, normal assignment applies. Changing an attribute, or a refresh that changes the rules, re-evaluates them.

### Holdouts

A holdout keeps a share of units out of every experiment it covers, so their long-term effect can be measured. Holdouts come in the context data (`holdouts`), and each experiment lists the holdouts covering it in `holdoutIds`; there is nothing to configure in the SDK.

For a covered experiment, the unit is drawn into an arm of each covering holdout, using the experiment's unit type:

- arm 0 holds the unit out;
- in a three-arm holdout (`all_full_on`, recognised by its three-way split), arm 1 holds the unit out of experiments that are not full-on, while full-on experiments assign normally;
- any other arm leaves the experiment to assign normally.

If any covering holdout holds the unit out, `treatment()` and `peek()` return variant 0, variables read the control variant's values, and the experiment queues no exposure of its own. Each covering holdout queues its own exposure (with the unit's arm as the variant) once per context and unit type, the first time a covered experiment is exposed, whether or not the unit was held out. `set_override()` and a matching assignment rule both win over a holdout, but the holdout's exposure is still queued. A unit's arm stays the same for the life of the context unless the holdout's iteration changes, and a refresh that changes which holdouts cover an experiment re-assigns it. Holdout ids with no matching holdout, and holdouts without a split, are ignored.

### Switchback Experiments

A switchback experiment (`randomizationType: "switchback"`) is randomized over clusters and time: every unit in the same cluster that reaches the scheduled draw gets that period's variant, and the variant changes on a fixed schedule. Units in one cluster can still be served differently: traffic eligibility is decided per serving unit (a traffic miss gets control), and overrides, assignment rules, audiences and custom assignments apply per context. There is nothing to configure in the SDK; set the units and the attributes that hold each unit's cluster.

- `switchbackClusters` lists, **in order**, a unit type and the attribute path that holds its cluster value. For each, a context unit of that type reads the attribute at the path. The first unit that gives a value serves the experiment and is the exposure unit, and its value is the cluster key. If a later unit gives a different value, the units disagree. The order is kept when the context data is decoded from JSON text or bytes (the `Client` fetch, `serde_json::from_str`). Through a `serde_json::Value` the order is the `Value`'s own: its objects sort their keys unless some crate in the build enables serde_json's `preserve_order` feature. Build `ContextData` from the response text, not with `serde_json::from_value`, so the result does not depend on how the `Value` was built.
- A path is `/`-separated (`geo/city`, `items/0/city`). A segment quoted with `'` or `"` is a literal key, and a `.` anywhere makes the path unreadable. The path reads attributes set with `set_attribute()`; among those set at or before the call, the latest wins.
- A non-empty string is used as-is, and an integer as its decimal text (`42` and `"42"` agree). Every floating-point number (including `3.0`), boolean, object, array, empty string and null gives no value. serde_json reads `-0` and integers beyond the `u64` range as floating-point numbers, so they give no value either (java-sdk keys them as `"0"` and their decimal text).
- The variant for a period is the platform's balanced-block draw over the raw cluster key (it is never hashed and never the unit uid), with `period = floor((now - switchbackStartAt) / switchbackPeriodMs)`.

Only `set_override()` applies when no unit gives a value, the units disagree, or the value is not in `switchbackClusterValues`: otherwise the result is variant 0 with no exposure. With no unit of a linked type the experiment does not apply. Before `switchbackStartAt`, or when the schedule cannot be served (an anchor that is not hour aligned, or is before the Unix epoch or at or after `10000-01-01T00:00:00Z`, a period of 0 or less, fewer than two arms, or a `split` whose length differs from `variants`; java-sdk draws over the split there, but this SDK never serves or exposes an arm that has no variant), the result is also variant 0 with no exposure; overrides, assignment rules, strict audiences and full-on still apply then. Otherwise, overrides, assignment rules (a `split` rule randomizes over the serving unit), strict audiences, full-on, traffic and custom assignments work as for unit experiments, with the same exposure flags. Holdouts never apply to a switchback.

The serving unit and cluster key are read once per period, so a `set_attribute()` later in the same period does not move the unit to another cluster. **Caller constraint:** changing a cluster attribute mid-period, before the period is exposed, is unsupported; set the cluster attributes before the first read of a switchback in a period. The change takes effect from the next period. Repeated reads of a period's cached assignment are exposed once; a rebuild in the same period (a refresh, or a custom assignment that changes its inputs) can expose it again, as for unit experiments. The exposure is stamped with the time that chose its period. The Collector resolves the cluster again at that time from the published attributes, so if a cluster attribute changed after the period's cluster was read, the exposure is stamped with the time the cluster was read instead, and the Collector sees the cluster the variant came from (java-sdk stamps the later call). A refresh that changes an experiment's audience or turns strict targeting on or off re-evaluates its cached period. On a shared variable key a switchback competes like any experiment (see [Shared variable keys](#shared-variable-keys)): if it is the first candidate the unit is in, it decides the key and is the one exposed, even when its period's variant lacks the key (a control with no config, say), and the default is returned; a switchback that is not assigned (for example a strict audience mismatch) is walked past without an exposure. The publish payload has no new fields; attributes are published with their timestamps as before. A refresh that changes the cluster map, allowed values, anchor, period length or design starts again and exposes again.

### Custom Assignments

Custom assignments allow you to set a specific variant for an experiment programmatically.

```rust
context.set_custom_assignment("exp_test_experiment", 1)?;

context.set_custom_assignments([
    ("exp_test_experiment", 1),
    ("exp_another_experiment", 0),
])?;
```

### Tracking Goals

Goals are created in the ABsmartly web console.

```rust
use serde_json::json;

context.track("payment", ())?;

context.track("purchase", json!({
    "item_count": 1,
    "total_amount": 1999.99
}))?;
```

### Publishing Pending Data

Sometimes it is necessary to ensure all events have been published to the ABsmartly collector before proceeding. You can explicitly call the `publish()` method.

```rust
context.publish()?;
```

The publisher installed by `Client` sends sequential requests targeting 9 MiB of UTF-8 JSON and 9,000 messages after unit expansion. A single event can use up to 10 MiB including shared attributes. HTTP 413 triggers smaller requests. A rejected event stays pending while other events can proceed. After the first HTTP 413, the publisher makes up to 32 more batch attempts. Two consecutive single-event HTTP 413 responses stop it sooner. Each retry round covers a fixed set of rejected events, so new rejections cannot keep pushing older events back. New events normally go first. If they interrupt an older retry, the next publish starts with the older events.

On any runtime, `publish()` waits for delivery and returns `Err` on failure. On partial success, the logger receives a `publish` event for the confirmed events before the `error` event. A later `publish()` or `finalize()` retries only unconfirmed events. Publishers supplied via `set_publisher()` still receive all pending events in one call.

### Finalizing

The `finalize()` method will ensure all events have been published to the ABsmartly collector, like `publish()`, and will also "seal" the context, preventing any further events from being tracked.

```rust
context.finalize()?;
```

If the publish fails, `finalize()` returns `Err` and the context stays open with its events pending, so you can call `finalize()` again.

### Custom Event Logger

You can set a custom event logger to handle SDK events. This is useful for debugging, analytics, or integrating with other systems.

```rust
context.set_event_logger(Box::new(|ctx, event_type, data| {
    match event_type {
        "exposure" => println!("Exposure event"),
        "goal" => println!("Goal tracked"),
        "error" => eprintln!("Error: {:?}", data),
        "ready" | "refresh" | "publish" | "finalize" => {}
        _ => {}
    }
}));
```

To receive the `ready` event (or the `error` event of a failed load), give the logger in `ContextOptions` when you create the context. A logger set later with `set_event_logger()` only receives the events that come after it.

```rust
let options = ContextOptions {
    event_logger: Some(Arc::new(|_ctx, event_type, data| {
        println!("{}: {:?}", event_type, data);
    })),
    ..Default::default()
};
let mut context = client.create_context(units, Some(options)).await?;
```

**Event Types**

| Event      | When                                               | Data                                   |
| ---------- | -------------------------------------------------- | -------------------------------------- |
| `error`    | Data load fails; the publisher returns an error from `publish()`, `finalize()` or `close()`; `refresh()` has no fetcher or its fetch fails; `refresh_with()` is called on a context that is not ready, finalizing or finalized; or `publish()`, `finalize()` or `close()` discards a failed context's events | `{"message": "<error>"}` (`None` from `become_failed()`) |
| `ready`    | Context turns ready                                | `ContextData` used to initialize       |
| `refresh`  | `refresh()` method succeeds                        | `ContextData` used to refresh          |
| `publish`  | A publish confirms some or all pending events      | `PublishParams` for confirmed events      |
| `exposure` | `treatment()` succeeds on first exposure           | `Exposure` enqueued for publishing     |
| `goal`     | `track()` method succeeds                          | `Goal` enqueued for publishing         |
| `finalize` | `finalize()` method succeeds the first time        | `None`                                 |

### Error Handling

The SDK uses Rust's `Result` type for error handling:

```rust
use absmartly::Error;

match context.set_unit("user_id", "12345") {
    Ok(_) => println!("Unit set successfully"),
    Err(msg) => println!("Error: {}", msg),
}
```

### Thread Safety

The Context is designed for single-threaded use. If you need to use it across threads, wrap it in appropriate synchronization primitives like `Arc<Mutex<Context>>`.

## Platform-Specific Examples

### Using with Axum

```rust
use axum::{
    routing::get,
    Router,
    extract::State,
    response::Html,
};
use absmartly::Client;
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    absmartly: Arc<Client>,
}

#[tokio::main]
async fn main() {
    let client = Client::new(
        "https://your-company.absmartly.io/v1",
        "YOUR-API-KEY",
        "website",
        "production",
    ).expect("Failed to initialize ABsmartly SDK");

    let state = AppState {
        absmartly: Arc::new(client),
    };

    let app = Router::new()
        .route("/", get(handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000")
        .await
        .unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn handler(State(state): State<AppState>) -> Html<String> {
    let units = [("session_id", "example-session-id")];

    let mut context = state.absmartly
        .create_context(units, None)
        .await
        .expect("Failed to create context");

    let treatment = context.treatment("exp_test_experiment");

    if let Err(e) = context.finalize() {
        eprintln!("ABsmartly finalize failed: {}", e);
    }

    if treatment == 0 {
        Html("<h1>Control Group</h1>".to_string())
    } else {
        Html("<h1>Treatment Group</h1>".to_string())
    }
}
```

### Using with Actix Web

```rust
use actix_web::{get, web, App, HttpServer, HttpResponse};
use absmartly::Client;
use std::sync::Arc;

struct AppState {
    absmartly: Arc<Client>,
}

#[get("/")]
async fn index(data: web::Data<AppState>) -> HttpResponse {
    let units = [("session_id", "example-session-id")];

    let mut context = data.absmartly
        .create_context(units, None)
        .await
        .expect("Failed to create context");

    let treatment = context.treatment("exp_test_experiment");

    if let Err(e) = context.finalize() {
        eprintln!("ABsmartly finalize failed: {}", e);
    }

    if treatment == 0 {
        HttpResponse::Ok().body("<h1>Control Group</h1>")
    } else {
        HttpResponse::Ok().body("<h1>Treatment Group</h1>")
    }
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    let client = Client::new(
        "https://your-company.absmartly.io/v1",
        "YOUR-API-KEY",
        "website",
        "production",
    ).expect("Failed to initialize ABsmartly SDK");

    let app_state = web::Data::new(AppState {
        absmartly: Arc::new(client),
    });

    HttpServer::new(move || {
        App::new()
            .app_data(app_state.clone())
            .service(index)
    })
    .bind(("127.0.0.1", 8080))?
    .run()
    .await
}
```

### Using with Rocket

```rust
use rocket::{State, get, routes};
use absmartly::Client;
use std::sync::Arc;

#[get("/")]
async fn index(client: &State<Arc<Client>>) -> String {
    let units = [("session_id", "example-session-id")];

    let mut context = client.create_context(units, None)
        .await
        .expect("Failed to create context");

    let treatment = context.treatment("exp_test_experiment");

    if let Err(e) = context.finalize() {
        eprintln!("ABsmartly finalize failed: {}", e);
    }

    if treatment == 0 {
        String::from("<h1>Control Group</h1>")
    } else {
        String::from("<h1>Treatment Group</h1>")
    }
}

#[rocket::main]
async fn main() {
    let client = Client::new(
        "https://your-company.absmartly.io/v1",
        "YOUR-API-KEY",
        "website",
        "production",
    ).expect("Failed to initialize ABsmartly SDK");

    rocket::build()
        .manage(Arc::new(client))
        .mount("/", routes![index])
        .launch()
        .await
        .unwrap();
}
```

## About A/B Smartly

**A/B Smartly** is the leading provider of state-of-the-art, on-premises, full-stack experimentation platforms for engineering and product teams that want to confidently deploy features as fast as they can develop them.

A/B Smartly's real-time analytics helps engineering and product teams ensure that new features will improve the customer experience without breaking or degrading performance and/or business metrics.

### Have a look at our growing list of clients and SDKs:

- [JavaScript SDK](https://www.github.com/absmartly/javascript-sdk)
- [Java SDK](https://www.github.com/absmartly/java-sdk)
- [PHP SDK](https://www.github.com/absmartly/php-sdk)
- [Swift SDK](https://www.github.com/absmartly/swift-sdk)
- [Vue2 SDK](https://www.github.com/absmartly/vue2-sdk)
- [Vue3 SDK](https://www.github.com/absmartly/vue3-sdk)
- [React SDK](https://www.github.com/absmartly/react-sdk)
- [Python3 SDK](https://www.github.com/absmartly/python3-sdk)
- [Go SDK](https://www.github.com/absmartly/go-sdk)
- [Ruby SDK](https://www.github.com/absmartly/ruby-sdk)
- [.NET SDK](https://www.github.com/absmartly/dotnet-sdk)
- [Dart SDK](https://www.github.com/absmartly/dart-sdk)
- [Flutter SDK](https://www.github.com/absmartly/flutter-sdk)
- [Rust SDK](https://www.github.com/absmartly/rust-sdk) (this package)
