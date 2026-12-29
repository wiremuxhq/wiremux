# Wiremux

![Wiremux. Map five LLM wires in-process.](docs/brand/social-preview.png)

[![CI](https://github.com/wiremuxhq/wiremux/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/wiremuxhq/wiremux/actions/workflows/ci.yml?query=branch%3Amain)
[![Security](https://github.com/wiremuxhq/wiremux/actions/workflows/security.yml/badge.svg?event=push)](https://github.com/wiremuxhq/wiremux/actions/workflows/security.yml?query=event%3Apush)
[![crates.io](https://img.shields.io/crates/v/wiremux?logo=rust)](https://crates.io/crates/wiremux)
[![docs.rs](https://img.shields.io/docsrs/wiremux?logo=docs.rs)](https://docs.rs/wiremux)
[![Release](https://img.shields.io/github/v/release/wiremuxhq/wiremux?logo=github&sort=semver)](https://github.com/wiremuxhq/wiremux/releases/latest)

[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](https://github.com/wiremuxhq/wiremux/blob/main/LICENSE)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/wiremuxhq/wiremux/badge)](https://securityscorecards.dev/viewer/?uri=github.com/wiremuxhq/wiremux)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/15097/badge)](https://www.bestpractices.dev/projects/15097)
[![FOSSA Status](https://github.com/wiremuxhq/wiremux/actions/workflows/fossa.yml/badge.svg?event=push)](https://github.com/wiremuxhq/wiremux/actions/workflows/fossa.yml?query=event%3Apush)
[![wiremux-auth](https://img.shields.io/crates/v/wiremux-auth?logo=rust&label=wiremux-auth)](https://crates.io/crates/wiremux-auth)

Wiremux turns Chat Completions, Messages, Responses, Gemini, and
Converse into one in-process request (`IrRequest`), then writes
another dialect. The same TOML profiles refresh vendor tokens. Your
application still runs the tool loop.

## Try this

Install the command:

```bash
cargo install wiremux --locked
```

Map one Chat Completions body to Messages. The new body is stdout.
Each change is one stderr line.

```bash
wiremux map --from chat --to messages <<'EOF'
{"model":"gpt-4o","messages":[{"role":"user","content":"ping"}]}
EOF
```

stdout:

```json
{"max_tokens":4096,"messages":[{"content":[{"text":"ping","type":"text"}],"role":"user"}],"model":"gpt-4o"}
```

stderr:

```text
degrade sampling.max_tokens: messages requires max_tokens
```

Messages requires a token budget. The map writes 4096. That changes
the request, so the line says degrade.

A client that already speaks Chat Completions can use another vendor
through the loopback proxy. The shipped `ollama` profile expects
Ollama to be serving already.

```bash
wiremux proxy --listen 127.0.0.1:8787 --from chat-completions --profile ollama
```

```bash
export OPENAI_BASE_URL=http://127.0.0.1:8787/v1
```

More proxy cases are in [`examples/proxy.md`](examples/proxy.md).

## Crates

| Crate | Job |
| --- | --- |
| [`wiremux`](https://crates.io/crates/wiremux) ([docs](https://docs.rs/wiremux)) | Dialect maps (`decode` / `encode` / stream) plus optional CLI and loopback proxy |
| [`wiremux-auth`](https://crates.io/crates/wiremux-auth) ([docs](https://docs.rs/wiremux-auth)) | Profile catalog and `TokenProvider` (static, OAuth, GCP, Azure, AWS) |

Maps-only hosts depend on `wiremux` with `default-features = false`.
That path does not pull clap, tokio, reqwest, or aws-lc.

This repository may be ahead of crates.io. Host attach notes in
[`docs/CONSUME.md`](docs/CONSUME.md) pin the published cut.

## Install

MSRV is 1.95 (see `rust-toolchain.toml`).

```bash
cargo add wiremux --no-default-features
cargo add wiremux-auth
```

CLI and proxy:

```bash
cargo install wiremux --locked
```

GitHub Release archives, provenance, and the other installers are
described in [`SUPPORT.md`](SUPPORT.md).

## Maps

Decode a vendor JSON body into `IrRequest`, then encode another wire.
The profile supplies vendor quirks. The load below skips shipped and
user profiles, so encode uses an empty quirk set.

```rust
use wiremux::{LoadOptions, Wire, decode, encode, load_profile_for_wire};

let src = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"ping"}]}"#;
let (ir, _loss) = decode(Wire::ChatCompletions, src).unwrap();
let profile = load_profile_for_wire(
    Wire::Messages,
    &LoadOptions {
        include_shipped: false,
        include_user_config: false,
        ..LoadOptions::default()
    },
)
.unwrap();
let (_out, _loss) = encode(Wire::Messages, &ir, &profile).unwrap();
```

Encode-side loss is `preserve`, `degrade`, `drop`, or `harderror`.

Run the same program from this tree:

```bash
cargo run -p wiremux --example remap --no-default-features
```

That example prints the encoded JSON. Loss, when there is any, is
the Debug form of the report on stderr.

`wiremux map` prints the encoded body on stdout and one stderr line
per change. It has no `--dump-loss` flag.

```text
degrade sampling.max_tokens: messages requires max_tokens
```

```bash
wiremux map --from chat --to messages request.json
```

Wires: `chat-completions` (CLI also accepts `chat`), `messages`,
`responses`, `gemini`, `converse`. Profile TOML uses
`wire = "chat-completions"`, not `wire = "chat"`.

## Auth and profiles

Shipped vendors are ordinary TOML. A gist uses the same schema, so a
rotated token URL, client id, or beta header does not need a crate
release. A profile cannot run a command or treat a URL as a script.
`$VAR`, `${VAR}`, and `{env:VAR}` expand to environment variables.
`profile validate` refuses a pasted `api_key` (including `apiKey`)
and does not print the value.

```bash
wiremux profile list
wiremux profile validate openai
wiremux auth status openai
```

| Situation | Result |
| --- | --- |
| No profile id (`--profile` or the positional argument) | Exits 1 |
| Profile `login` field | The command follows that field |
| `openai-codex-oauth` | Exits 2. Login stays off until Wiremux publishes a client id. Use `openai-codex` for an API key. Do not set a product client id. |
| `login = "setup-token"` (shipped Anthropic) | Prints `setup_token_hint` and exits 2 |

`wiremux profile ingest` writes user-dir profiles from
[models.dev](https://models.dev/api.json) (default) or LiteLLM
(`--source litellm`). `--dry-run` prints the paths and does not
write. Catalog misses fail closed.

```bash
wiremux profile ingest --dry-run
```

## Proxy

Loopback only (`127.0.0.1`). Incoming harness dialect is `--from`.
Upstream comes from `--profile`.

```bash
wiremux proxy --from chat-completions --profile ollama --dump-loss
```

The default listen address is `127.0.0.1:0`. After bind, stdout prints
`listening on 127.0.0.1:<port>`. Point the harness at that address.
A bad `--listen` value and `--read-timeout-secs 0` are reported
before the profile is loaded.

`--dump-loss` prints `loss.encode:` plus each loss event on stderr
per request.

## Host attach

How a host application should pin, wrap `TokenProvider`, and map at
the adapter boundary: [`docs/CONSUME.md`](docs/CONSUME.md).

Architecture (IR, loss, what stays in the host):
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

Copy-paste examples: [`examples/`](examples/).

## Status

0.x. Public IR and error enums are `#[non_exhaustive]`. Dual license
[MIT](LICENSE) OR [Apache-2.0](LICENSE-APACHE).

## Out of scope

This crate is not a LiteLLM clone, not a desktop switcher, and not a
subscription pool. It does not ship a public Claude-Pro-in-Codex,
Cline, or OpenCode preset.

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md). `make check` is the local
gate. Commits need `git commit -s` (DCO). Questions:
[`SUPPORT.md`](SUPPORT.md). Maintainer rules:
[`GOVERNANCE.md`](GOVERNANCE.md).

Security reports go to [`SECURITY.md`](SECURITY.md), not a public
issue.
