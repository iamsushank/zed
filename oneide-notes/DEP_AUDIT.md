# OpenIDEA ide-* crates into Zed workspace: dependency audit

Scope: 51 crates under /Users/sushank/openidea/crates/ide-* (note `ide-docker`, `ide-flutter`, `ide-tools` exist on disk but are not listed in OpenIDEA root `[workspace.dependencies]`; they are included here). Sources: both Cargo.toml files and both Cargo.lock files (no build was run).

Versions: "OpenIDEA req" is the requirement written in the manifests (workspace table resolved), "Zed locked" is read from /Users/sushank/oneide/Cargo.lock (all locked copies, `(git)` = git source).

## 1. Summary

External crates reached through normal/build deps of ide-* crates: **160** (plus 4 dev-only: criterion, insta, proptest, wat).

| Class | Count | Meaning |
|---|---|---|
| COMPATIBLE | 89 | A Zed-locked version satisfies the OpenIDEA requirement (of these, 5 resolve to a git/forked source in Zed) |
| COMPATIBLE-BUMP | 3 | Same semver bucket, but Zed lock is below the required minimum: one `cargo update -p <crate>` |
| CONFLICT | 11 | Different incompatible version in Zed; can coexist as two copies (rename needed when Zed has a workspace entry) but costs build time and splits types |
| CONFLICT-HARD | 3 | Cannot coexist (`links` key) or Zed pins a fork: must be resolved (tree-sitter, sqlx/libsqlite3-sys, lsp-types) |
| OPENIDEA-ONLY | 54 | Not in Zed Cargo.lock at all (of which 25 are tree-sitter grammars) |

(`libsqlite3-sys` is not a direct dependency; it is shown in the conflict table because it is what makes `sqlx` a hard conflict.)

Other headline facts:

- **No ide-* crate depends on `tauri*`** in any Cargo.toml (0 matches). `tauri` appears only in comments/doc strings and as a path-matching string inside the `ide-command` proc macro (it recognises `#[tauri::command]` attributes written in src-tauri), a handful of string literals in ide-host/ide-spell. Nothing to strip for linking.
- **`specta` is used by 40 crates** (`specta = "=2.0.0-rc.25" [derive]`): agent, ai, analysis, android, build, core, coverage, dap, db, docker, extension, fonts, github, heap, host, http, index, jvm-inspect, language, lsp, notebook, p4, plugin, profiler, remote, run, scaffold, sdk, search, spell, ssh, streams, syntax, terminal, text, tools, vcs, vfs, web, workspace. `specta-typescript` (0.0.12) by ide-core, ide-extension, ide-host, ide-notebook. Neither exists in Zed. Resolution: make optional via a feature (`specta = { workspace = true, optional = true }` plus `cfg_attr(feature = "specta", derive(specta::Type))`) or strip the derives; ZED_FORK_PLAN.md already plans this.
- Because ide-* crates inherit via `foo.workspace = true`, vendoring into the Zed root means every key of OpenIDEA `[workspace.dependencies]` the crates use must be added to Zed root, and where Zed already has the same key (serde, tokio, regex, toml, toml_edit, reqwest, rustls, image, jsonschema, sqlx, jupyter-zmq-client, tree-sitter, lsp-types, ...) the Zed spec wins, so features must be added per crate (`tokio = { workspace = true, features = [...] }`) or the crates must be edited to point at renamed deps.

## 2. CONFLICT table (includes COMPATIBLE-BUMP at the end)

Ordered hardest first. "Zed locked" lists every locked copy.

| Crate | OpenIDEA req (features) | OpenIDEA locked | Zed workspace entry | Zed locked | ide-* crates using it | Class | Suggested resolution |
|---|---|---|---|---|---|---|---|
| tree-sitter | 0.25 | 0.25.10 |  git@80e2aa24 | 0.28.0(git) | dap, language, streams, syntax | CONFLICT-HARD | Zed uses git tree-sitter 0.28.0 (rev 80e2aa24) pinned via [workspace.dependencies] and a [patch.crates-io] on tree-sitter-language. The crate has links="tree-sitter" so 0.25 cannot coexist. Port ide-syntax/ide-language/ide-analysis/ide-index to the 0.28 API (use `tree-sitter.workspace = true`); re-check query execution, ParseOptions/ParseState and tree-walking usage. |
| sqlx | 0.9 git@9894985a [no-default,runtime-tokio,tls-rustls-ring-webpki,sqlite,postgres,mysql] | 0.9.0 | 0.8 [no-default] | 0.8.6 | agent, db | CONFLICT-HARD | ide-db needs the l0ng-ai sqlx 0.9 git fork (libsqlite3-sys 0.39). Zed has sqlx 0.8.6 (collab only) and libsqlite3-sys 0.30.1 (bundled, for sqlez). links="sqlite3" forbids both. Options: bump Zed libsqlite3-sys to 0.39 and sqlx to the fork (touches sqlez + collab), build ide-db as a sidecar/separate workspace, or drop its sqlite feature. |
| libsqlite3-sys (transitive of sqlx) | via sqlx fork | 0.39.1 | `libsqlite3-sys 0.30.1 [bundled]` | 0.30.1 | ide-db, ide-agent (through sqlx) | CONFLICT-HARD | links = "sqlite3": only one copy per graph. Needs Zed `sqlez` moved to 0.39 or sqlx sqlite dropped from ide-db/ide-agent. |
| wasmtime | 51.0.1 [no-default,runtime,cranelift,component-model,std,parallel-compilation,async] | 51.0.1 | 48.0.7 [no-default,anyhow,async,demangle,runtime,cranelift,component-model,incremental-cache,parallel-compilation] | 48.0.11 | plugin | CONFLICT | Zed 48.0.11 (ws 48.0.7), OpenIDEA 51.0.1 with async+parallel-compilation. Coexists (no links clash in 48 vs 51 non-c-api crates) but doubles a very heavy build. Port ide-plugin down to 48 API or reuse extension_host. |
| wasmtime-wasi | 51.0.1 [no-default,p2] | 51.0.1 | 48.0.7 [no-default,p2] | 48.0.7 | plugin | CONFLICT | Same as wasmtime: 48.0.7 vs 51.0.1 (p2 feature). |
| lsp-types | 0.97 | 0.97.0 |  git@82d7fc66 | 0.95.1(git) | lsp | CONFLICT-HARD | Zed uses zed-industries/lsp-types fork 0.95.1 (rev 82d7fc66) as a [workspace.dependencies] git dep; ide-lsp uses crates.io 0.97. Types cross crate boundaries only inside ide-lsp, so they can coexist under a renamed dep (`lsp-types-097 = { package = "lsp-types", version = "0.97" }`), but ide-lsp duplicates Zed `lsp`; recommended: do not vendor ide-lsp, or rewrite on Zed `lsp` crate. |
| reqwest | 0.13 [no-default,rustls-no-provider,http2,charset,socks,gzip,deflate,brotli]; 0.13 [no-def... | 0.13.5 | 0.12.15-zed git@33bc764a [no-default,http2,macos-system-configuration,rustls-tls-native-roots,socks,stream] | 0.11.27, 0.12.24 | agent, ai, dap, db, host, http, notebook | CONFLICT | Zed ws dep is zed-industries/reqwest git (0.12.15-zed; default-features off, rustls-tls-native-roots, http2, socks, stream, macos-system-configuration). OpenIDEA uses crates.io 0.13 (rustls-no-provider, gzip, deflate, brotli, charset, query). Coexistence is possible only via rename (`reqwest13 = { package = "reqwest", version = "0.13", ... }`), adding a 3rd reqwest major to the build. Better: move ide-http/ide-ai/ide-tools onto Zed `http_client` / `reqwest_client`. |
| jupyter-zmq-client | =2.0.0 [no-default,tokio-runtime,ring] | 2.0.0 | 3.0.0 [no-default,async-dispatcher-runtime,aws-lc-rs] | 3.0.1 | notebook | CONFLICT | OpenIDEA pins =2.0.0 (tokio-runtime, ring); Zed ws dep is 3.0.0 (async-dispatcher-runtime, aws-lc-rs), locked 3.0.1. Major differs; zeromq 0.6 vs Zed 0.7. Move ide-notebook to Zed versions (needs runtime feature swap) or use Zed `repl`. |
| zeromq | 0.6 [no-default,tokio-runtime,tcp-transport] | 0.6.0 |  | 0.7.0 | notebook | CONFLICT | OpenIDEA 0.6 (tokio-runtime, tcp-transport) vs Zed lock 0.7.0 (via jupyter-zmq-client 3). Follows jupyter-zmq-client resolution. |
| notify | 8 | 8.2.0 |  | 9.0.0-rc.4(git) | db, host, vcs, vfs | CONFLICT | Zed patches notify/notify-types to zed-industries/notify git (9.0.0-rc.4) so crates.io 8.x req cannot be patched; both would build. Port ide-vfs watcher to `notify` 9 (workspace) or drop in favour of Zed `fs`/`worktree` watching. |
| tree-sitter-md | 0.5.3 | 0.5.3 |  git@b596e737 | 0.3.2(git) | language | CONFLICT | Zed uses its own fork zed-industries/tree-sitter-markdown 0.3.2 (git) for markdown; OpenIDEA wants crates.io 0.5.3. Reuse Zed fork via workspace and re-check the queries in ide-language, or rename the dep. 0.5.x grammar API differs (block+inline split). |
| tree-sitter-css | 0.25.0 | 0.25.0 | 0.23 | 0.23.2 | language | CONFLICT | Zed ws `tree-sitter-css = "0.23"`, OpenIDEA 0.25.0. Both build (grammar crates are independent); bump Zed to 0.25 only if languages/ crate there tolerates it, else rename the dependency. |
| toml_edit | 0.25 | 0.25.17+spec-1.1.0 | 0.22 [no-default,parse] | 0.22.27, 0.23.7 | agent, db, run, workspace | CONFLICT | OpenIDEA 0.25 vs Zed ws 0.22 (parse only; 0.23.7 also in lock). Coexistence is fine via rename; API port small. |
| jsonschema | 0.33 [no-default] | 0.33.0 | 0.51 [no-default] | 0.51.0 | host | CONFLICT | OpenIDEA 0.33 (-default) vs Zed ws 0.51 (-default). Same major.minor line not shared; port to 0.51 API or rename. |
| winreg | 0.56 | 0.10.1, 0.56.0 |  | 0.50.0, 0.55.0 | cli, workspace | CONFLICT | Windows only. OpenIDEA 0.56 vs Zed locked 0.50 and 0.55 (transitive). Coexists; or pin ide-cli/ide-workspace to 0.55. |
| tree-sitter-c | 0.24.2 | 0.24.2 | 0.24.1 | 0.24.1 | language | COMPATIBLE-BUMP | Zed ws `tree-sitter-c = "0.24.1"` locks 0.24.1; ide-language pins 0.24.2. Bump ws to 0.24.2. |
| tree-sitter-elixir | 0.3.5 | 0.3.5 | 0.3 | 0.3.4 | language | COMPATIBLE-BUMP | Zed ws "0.3" locks 0.3.4; OpenIDEA pins 0.3.5. `cargo update -p tree-sitter-elixir`. |
| zip | 9.2.3 [no-default,deflate] | 9.2.3 |  | 9.1.3 | build, db, extension, host, lsp, run, sdk, tools, vfs, workspace | COMPATIBLE-BUMP | Zed locks 9.1.3 (transitive, not a ws dep). Add `zip = { version = "9.2.3", default-features = false, features = ["deflate"] }` to Zed ws and `cargo update -p zip`. |

### 2a. Notes on the hard conflicts

- **tree-sitter**: Zed uses git `tree-sitter/tree-sitter` rev 80e2aa24 (crate version 0.28.0, `links = "tree-sitter"` confirmed in the checkout under ~/.cargo/git), plus `[patch.crates-io] tree-sitter-language` -> same git rev (0.1.8). OpenIDEA uses crates.io 0.25.10 and `tree-sitter-language` 0.1.9. Users of core: ide-dap, ide-language, ide-streams, ide-syntax (API surface seen: Node, tree-walking API, Tree, Language, Query types, Point, ParseOptions, ParseState). Grammar crates only depend on `tree-sitter-language` (not the core) in both locks, so they are core-version agnostic; the patched `tree-sitter-language` 0.1.8 applies to all crates.io grammars, which is fine unless some grammar requires `>=0.1.9` (check when resolving: tree-sitter-language 0.1.9 is in OpenIDEA lock). Also `ide-language/build.rs` hashes the *workspace* Cargo.lock and reads `../../languages` and `queries/`; see section 6.
- **sqlx / libsqlite3-sys**: OpenIDEA depends on a git fork `l0ng-ai/sqlx` rev 9894985a (version 0.9, features runtime-tokio, tls-rustls-ring-webpki, sqlite, postgres, mysql) with libsqlite3-sys 0.39.1, because of RUSTSEC-2026-0459. Zed has `sqlx 0.8 default-features=false` (used by collab only) and `libsqlite3-sys 0.30.1 [bundled]` for `crates/sqlez`. `ide-agent` also lists sqlx (sqlite likely), as does `ide-db`.
- **lsp-types**: single user (ide-lsp). Zed fork 0.95.1 vs crates.io 0.97.0: field/type changes (e.g. notebooks, inline completion, `Uri` type from fluent-uri). Since ide-lsp functionally duplicates Zed `lsp`, the cheapest path is to not vendor ide-lsp or to wrap it behind Zed `lsp`.
- **reqwest**: 7 crates (agent, ai, dap, db, host, http, notebook). Zed ws entry is a fork at 0.12.15-zed; lock also has crates.io 0.11.27 and 0.12.24 transitive. OpenIDEA 0.13 with `rustls-no-provider` + brotli/gzip/deflate/charset/query features. Adding it as renamed dependency makes four reqwest copies.
- **rustls crypto provider**: OpenIDEA enables rustls `ring` only (and reqwest `rustls-no-provider`); Zed locks both `ring` 0.17.14 and `aws-lc-rs` 1.19.0 (reqwest fork + jupyter-zmq-client 3 use aws-lc-rs). With both features enabled in one graph, rustls cannot auto-pick a default provider: ide-* code must install one explicitly (`rustls::crypto::ring::default_provider().install_default()`) before any TLS use, otherwise first TLS handshake panics.
- **notify**: Zed `[patch.crates-io]` replaces `notify` and `notify-types` with zed-industries/notify git (9.0.0-rc.4). OpenIDEA requires `8` (locks 8.2.0) which the patch cannot satisfy, so cargo ignores the patch for these crates (warning) and builds both; 4 crates (ide-db, ide-host, ide-vcs, ide-vfs) use it. Port to 9.0 rc API (Event kinds mostly the same; `RecommendedWatcher::new` signature stable).
- **wasmtime**: only ide-plugin. 51.0.1 (features runtime, cranelift, component-model, std, parallel-compilation, async) + wasmtime-wasi 51 (p2). Zed `wasmtime 48.0.7` (locked 48.0.11). Both are heavy; coexistence has no `links` clash except `wasmtime-c-api-impl` (not used). ide-plugin also generates bindings from `wit/` at the OpenIDEA root.
- **jupyter-zmq-client / zeromq**: only ide-notebook; Zed uses 3.0.0/0.7 in its `repl` crate (feature `async-dispatcher-runtime`, aws-lc-rs), OpenIDEA needs `=2.0.0` with `tokio-runtime`+`ring`. `jupyter-protocol =2.0.3` matches Zed (same).

## 3. tree-sitter grammar comparison

Both locks show every grammar depending only on `tree-sitter-language` (no direct dependency on the core), so grammars do not pin a core version; the core conflict is 0.25.10 (OpenIDEA, crates.io) vs 0.28.0 (Zed, git). OpenIDEA grammar crates are all consumed by `ide-language`.

| Grammar crate | OpenIDEA req / locked | Zed ws entry | Zed locked | Class |
|---|---|---|---|---|
| tree-sitter | 0.25 / 0.25.10 |  git@80e2aa24 | 0.28.0(git) | CONFLICT-HARD |
| tree-sitter-bash | 0.25.1 / 0.25.1 | 0.25.1 | 0.25.1 | COMPATIBLE |
| tree-sitter-c | 0.24.2 / 0.24.2 | 0.24.1 | 0.24.1 | COMPATIBLE-BUMP |
| tree-sitter-c-sharp | 0.23.5 / 0.23.5 | - | - | OPENIDEA-ONLY |
| tree-sitter-cmake | 0.7.4 / 0.7.5 | - | - | OPENIDEA-ONLY |
| tree-sitter-cpp | 0.23.4 / 0.23.4 |  git@5cb9b693 | 0.23.4(git) | COMPATIBLE (Zed git source) |
| tree-sitter-css | 0.25.0 / 0.25.0 | 0.23 | 0.23.2 | CONFLICT |
| tree-sitter-dart | 0.2.0 / 0.2.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-elixir | 0.3.5 / 0.3.5 | 0.3 | 0.3.4 | COMPATIBLE-BUMP |
| tree-sitter-fsharp | 0.3.13 / 0.3.13 | - | - | OPENIDEA-ONLY |
| tree-sitter-gdscript | 6.1.0 / 6.1.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-go | 0.25.0 / 0.25.0 |  git@6862a49e | 0.25.0(git) | COMPATIBLE (Zed git source) |
| tree-sitter-graphql | 0.3.0 / 0.3.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-haskell | 0.24.1 / 0.24.1 | - | - | OPENIDEA-ONLY |
| tree-sitter-hcl | 1.1.0 / 1.1.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-html | 0.23.2 / 0.23.2 | 0.23 | 0.23.2 | COMPATIBLE |
| tree-sitter-java | 0.23.5 / 0.23.5 | - | - | OPENIDEA-ONLY |
| tree-sitter-javascript | 0.25.0 / 0.25.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-json | 0.24.8 / 0.24.8 | 0.24 | 0.24.8 | COMPATIBLE |
| tree-sitter-kotlin-ng | 1.1.0 / 1.1.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-language | 0.1 / 0.1.9 | - | 0.1.8(git) | COMPATIBLE (Zed git source) |
| tree-sitter-lua | 0.5.0 / 0.5.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-make | 1.1.1 / 1.1.1 | - | - | OPENIDEA-ONLY |
| tree-sitter-md | 0.5.3 / 0.5.3 |  git@b596e737 | 0.3.2(git) | CONFLICT |
| tree-sitter-nix | 0.3.0 / 0.3.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-objc | 3.0.2 / 3.0.2 | - | - | OPENIDEA-ONLY |
| tree-sitter-ocaml | 0.26.0 / 0.26.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-odin | 1.3.0 / 1.3.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-php | 0.25.1 / 0.25.1 | - | - | OPENIDEA-ONLY |
| tree-sitter-prisma-io | 1.6.0 / 1.6.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-proto | 0.6.0 / 0.6.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-python | 0.25.0 / 0.25.0 | 0.25 | 0.25.0 | COMPATIBLE |
| tree-sitter-ruby | 0.23.1 / 0.23.1 | 0.23 | 0.23.1 | COMPATIBLE |
| tree-sitter-rust | 0.24.2 / 0.24.2 | 0.24.2 | 0.24.2 | COMPATIBLE |
| tree-sitter-scala | 0.26.3 / 0.26.3 | - | - | OPENIDEA-ONLY |
| tree-sitter-swift | 0.7.4 / 0.7.4 | - | - | OPENIDEA-ONLY |
| tree-sitter-toml-ng | 0.7.0 / 0.7.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-typescript | 0.23.2 / 0.23.2 |  git@e2c53597 | 0.23.2(git) | COMPATIBLE (Zed git source) |
| tree-sitter-xml | 0.7.0 / 0.7.0 | - | - | OPENIDEA-ONLY |
| tree-sitter-yaml | 0.7.2 / 0.7.2 | 0.7.2 | 0.7.2 | COMPATIBLE |
| tree-sitter-zig | 1.1.2 / 1.1.2 | - | - | OPENIDEA-ONLY |

Grammars Zed has that OpenIDEA does not (no action): tree-sitter-diff, tree-sitter-embedded-template, tree-sitter-gitcommit, tree-sitter-gomod, tree-sitter-gowork, tree-sitter-heex, tree-sitter-jsdoc, tree-sitter-regex.

## 4. OPENIDEA-ONLY crates (not in Zed Cargo.lock)

| Crate | OpenIDEA req (features) | Locked | ide-* crates | Note |
|---|---|---|---|---|
| ast-grep-core | =0.40.1 | 0.40.1 | analysis | structural search in ide-analysis, pulls its own tree-sitter binding (check it is compatible with the core in use) |
| bb8 | 0.9 | 0.9.1 | db | connection pool |
| blake3 | 1 | 1.8.7 | agent, build, db, extension, host, index, language, plugin, run, tools, vcs, workspace | hash (ide-index, ide-core etc.) |
| ed25519-dalek | 3 | 3.0.0 | extension | plugin signature verification (3.0.0) |
| gix | 0.90 [no-default,sha1,sha256,status,blob-diff,revision,index,dirwalk,parallel,mailmap]; 0.90 [no-def... | 0.90.0 | vcs, vfs | pure-Rust git; Zed uses the `git` CLI via crates/git, no gix/git2 in Zed lock |
| grep-matcher | 0.1 | 0.1.9 | search | ripgrep engine |
| grep-regex | 0.1 | 0.1.14 | search | ripgrep engine |
| grep-searcher | 0.1 | 0.1.17 | search | ripgrep engine; Zed `search`/`project` use own regex path, but `ignore`/`globset`/`regex` are shared |
| gtk | 0.19 | 0.19.0 | clipboard, drag-out | Linux only (ide-drag-out), gtk 0.19 (gtk3) |
| iroh | 1.3 | 1.6.0 | pair | QUIC p2p for phone pairing; pulls quinn-based stack (Zed lock has quinn 0.11.9 too) |
| keyring | 4.2 | 4.2.0 | ssh | OS credential store; Zed uses `credentials_provider` (oo7 on Linux, security-framework on macOS) |
| keyring-core | 1 | 1.0.1 | ssh | see keyring |
| minisign-verify | 0.3 | 0.3.0 | tools | plugin/update signature verification |
| objc2-cf-network | 0.3 [no-default,std,CFProxySupport] | 0.3.2 | http | macOS proxy lookup |
| oracledb | =26.0.0-beta.5 | 26.0.0-beta.5 | db | pure-Rust Oracle driver pinned to a beta |
| pep508_rs | 0.9.2 | 0.9.2 | sdk | Python requirement parsing (ide-sdk) |
| portable-pty | 0.9 | 0.9.0 | core, dap, run, terminal | Zed terminal uses alacritty_terminal (zed fork) |
| qrcode | 0.14 [no-default,svg] | 0.14.1 | host | pairing QR code |
| redb | 4 | 4.4.0 | index, vcs | index store |
| ropey | 1.6 [no-default,simd] | 1.6.1 | text | Zed uses its own `rope` crate |
| rquickjs | 0.14 [bindgen] | 0.14.0 | http | embedded JS engine with bindgen; adds rquickjs-sys build (links) and bindgen/libclang need |
| russh | 0.65 [no-default,ring,rsa,flate2] | 0.65.1 | ssh | SSH client; Zed uses system ssh via `remote` |
| russh-sftp | 2.4 | 2.4.0 | ssh | SFTP over russh |
| specta | =2.0.0-rc.25 [derive] | 2.0.0-rc.25 | agent, ai, analysis, android, build, core, coverage, dap, db, docker, extension, fonts, github, heap, host, http, index, jvm-inspect, language, lsp, notebook, p4, plugin, profiler, remote, run, scaffold, sdk, search, spell, ssh, streams, syntax, terminal, text, tools, vcs, vfs, web, workspace |  |
| specta-typescript | 0.0.12 | 0.0.12 | core, extension, host, notebook |  |
| spellbook | 0.4 | 0.4.2 | spell | Hunspell dictionary engine for ide-spell |
| suppaftp | 12.2.1 [no-default,tokio-rustls-ring] | 12.2.1 | ssh | FTP for ide-ssh |
| tar | 0.4 | 0.4.46 | tools, vfs | archive extraction |
| tiberius | 0.13 [no-default,tds73,rustls,sql-browser-tokio,winauth] | 0.13.0 | db | MSSQL driver |

OPENIDEA-ONLY tree-sitter grammars (25): c-sharp, cmake, dart, fsharp, gdscript, graphql, haskell, hcl, java, javascript, kotlin-ng, lua, make, nix, objc, ocaml, odin, php, prisma-io, proto, scala, swift, toml-ng, xml, zig (all used by ide-language, all depend only on tree-sitter-language).

Dev-only crates (not counted above): 
- criterion (used as dev-dep by ide-heap, ide-host, ide-index, ide-language, ide-lsp, ide-search, ide-text): OpenIDEA locked 0.5.1; Zed locked 0.8.2
- insta (used as dev-dep by ide-scaffold, ide-search): OpenIDEA locked 1.49.0; Zed locked absent
- proptest (used as dev-dep by ide-heap, ide-jdwp, ide-text): OpenIDEA locked 1.12.0; Zed locked 1.12.0
- wat (used as dev-dep by ide-plugin): OpenIDEA locked 1.258.3; Zed locked absent

## 5. COMPATIBLE crates (no action beyond feature checks)

| Crate | OpenIDEA req | Zed ws entry | Zed locked | Note |
|---|---|---|---|---|
| aho-corasick | 1 | 1.1 | 1.1.3 |  |
| anyhow | 1 | 1.0.86 | 1.0.104 |  |
| base64 | 0.22 | 0.22 | 0.21.7, 0.22.1, 0.23.1 |  |
| block2 | 0.6 | 0.6 | 0.5.1, 0.6.2 |  |
| bytes | 1 | 1.0 | 0.4.12, 1.12.1 |  |
| chardetng | 0.1 | 0.1 | 0.1.17 |  |
| dirs | 6 | 6.0 | 6.0.0 |  |
| dunce | 1 | 1.0 | 1.0.5 |  |
| encoding_rs | 0.8 | 0.8 | 0.8.35 |  |
| flate2 | 1 |  | 1.1.8 |  |
| futures | 0.3 | 0.3.34 | 0.1.31, 0.3.34 |  |
| getrandom | 0.3 |  | 0.2.16, 0.3.4, 0.4.1 |  |
| globset | 0.4 | 0.4 | 0.4.17 |  |
| heck | 0.5 | 0.5 | 0.4.1, 0.5.0 |  |
| hex | 0.4 | 0.4.3 | 0.4.3 |  |
| hmac | 0.13.0 |  | 0.12.1, 0.13.0 |  |
| http | 1 | 1.1 | 0.2.12, 1.3.1 | Zed ws "1.1" |
| http-body-util | 0.1 |  | 0.1.3 |  |
| hyper | 1 [http1,server]; 1 [client,http1,server] |  | 0.14.32, 1.11.1 | Zed has 0.14 and 1.11.1 |
| hyper-util | 0.1 [no-default,tokio]; 0.1 [no-default,client-proxy,client-proxy-syst... |  | 0.1.17 |  |
| ignore | 0.4 | 0.4.22 | 0.4.24 |  |
| image | 0.25 [no-default,png,jpeg,gif,webp] | 0.25.1 [no-default,bmp,dds,exr,ff,gif,hdr,ico,jpeg,png,pnm,q | 0.25.10 | Zed ws superset of formats; ok. |
| jiff | 0.2 |  | 0.2.15, 1.1.1 | ok |
| jupyter-protocol | =2.0.3 | 2.0.3 | 2.0.3 |  |
| libc | 0.2 | 0.2 | 0.2.186 |  |
| md-5 | 0.11.0 |  | 0.10.6, 0.11.0 |  |
| memchr | 2 |  | 2.8.3 |  |
| memmap2 | 0.9 |  | 0.9.11 |  |
| nucleo-matcher | 0.3 |  | 0.3.1 |  |
| objc2 | 0.6 [no-default,std] | 0.6 | 0.5.2, 0.6.3 |  |
| objc2-app-kit | 0.3 [no-default,std,NSBitmapImageRep,NSImageRep,NSPasteboard]; 0.3 [no... | 0.3.2 [no-default] | 0.2.2, 0.3.2 |  |
| objc2-core-foundation | 0.3 [no-default,std,CFArray,CFDictionary,CFNumber,CFString,CFURL]; 0.3... | =0.3.2 [no-default] | 0.3.2 | Zed pins =0.3.2 |
| objc2-core-text | 0.3 [no-default,std,CTFontCollection,CTFontDescriptor,CTFontTraits] |  | 0.3.2 |  |
| objc2-foundation | 0.3 [no-default,std,NSArray,NSData,NSDictionary,NSEnumerator,NSObject,... | =0.3.2 [no-default,NSArray,NSAttributedString,NSBundle,NSCod | 0.2.2, 0.3.2 | Zed pins =0.3.2 with many features; unify |
| objc2-uniform-type-identifiers | 0.3 [no-default,std,UTCoreTypes,UTType] |  | 0.3.2 |  |
| open | 5 |  | 5.3.2 |  |
| parking_lot | 0.12 | 0.12.1 | 0.12.5 | ok; OpenIDEA lock also has 0.13 for one transitive |
| percent-encoding | 2 | 2.3.2 | 2.3.2 |  |
| png | 0.18 |  | 0.18.0 |  |
| postcard | 1.1 [no-default,use-std] |  | 1.1.3 |  |
| proc-macro2 | 1 | 1.0.93 | 1.0.107 |  |
| quick-xml | 0.42 | 0.41 | 0.30.0, 0.37.5, 0.39.3, 0.41.0, 0.42.0 |  |
| quote | 1 | 1.0.9 | 1.0.47 |  |
| raw-window-handle | 0.6 |  | 0.6.2 |  |
| rayon | 1 | 1.8 | 1.11.0 |  |
| regex | 1 | 1.5 [no-default,std,perf] | 1.12.3 | Zed ws default-features=false [std, perf]; ide-* crates use `regex.workspace` with default features. Add features per crate. |
| regex-lite | 0.1 |  | 0.1.8 |  |
| regex-syntax | 0.8 |  | 0.8.11 |  |
| roxmltree | 0.21 |  | 0.20.0, 0.21.2 |  |
| rsa | 0.10.0-rc.18 [sha2,pkcs5] | 0.10 [no-default,encoding,getrandom,std] | 0.9.10, 0.10.0 | OpenIDEA 0.10.0-rc.18 accepts Zed locked 0.10.0 |
| rustix | 1 [fs]; 1.1 [event,fs,process,system]; 1.1 [fs,process] | 1.1 [fs] | 1.1.6 |  |
| rustls | 0.23 [no-default,ring,std,tls12,logging] | 0.23.26 | 0.23.46 | Zed ws `0.23.26`; features see provider note. |
| rustls-platform-verifier | 0.7 | 0.7 | 0.7.0 |  |
| semver | 1; 1.0.28 | 1.0 [serde] | 1.0.28 |  |
| serde | 1 [derive] | 1.0 [rc] | 1.0.229 | Zed ws adds `rc`; ide-* use `derive`. OK after unification. |
| serde_json | 1; 1 [raw_value] | 1.0.144 [preserve_order,raw_value] | 1.0.154 |  |
| sha1 | 0.10; 0.11.0 |  | 0.10.6, 0.11.0 |  |
| sha2 | 0.11.1; 0.10 | 0.10 | 0.10.9, 0.11.1 | OpenIDEA uses both 0.10 and 0.11.1 (ide-* two versions); Zed lock has both |
| similar | 2.7 [no-default] | 2.7 | 2.7.0 |  |
| syn | 2 [full] | 2.0 [no-default,proc-macro] | 1.0.109, 2.0.117, 3.0.3 |  |
| tempfile | 3 | 3.20.0 | 3.27.0 | Zed ws 3.20.0, locked 3.27.0 |
| thiserror | 2 | 2.0.12 | 1.0.69, 2.0.21 |  |
| tokio | 1 [rt-multi-thread,macros,sync,time,process,io-util,fs]; 1 [rt-multi-t... | 1 | 1.54.1 | Zed ws entry has NO features (`tokio = "1"`); ide-* need rt-multi-thread, macros, sync, time, process, io-util, fs, net, io-std, signal per crate. Both locked 1.54.1. |
| tokio-rustls | 0.26 [no-default] | 0.26 [no-default] | 0.26.4 |  |
| tokio-tungstenite | 0.28 [no-default,connect,__rustls-tls] |  | 0.20.1, 0.28.0 |  |
| tokio-util | 0.7 [rt]; 0.7 [rt,compat] |  | 0.7.18 |  |
| toml | 0.9 | 0.9 [no-default,std,serde,parse] | 0.5.11, 0.8.23, 0.9.8 | Zed ws 0.9 [-default,std,serde,parse] vs OpenIDEA 0.9 defaults (adds display). Add `display` per crate if serialising. |
| tracing | 0.1 | 0.1.40 | 0.1.44 |  |
| tracing-subscriber | 0.3 [env-filter,fmt] | 0.3 | 0.3.22 |  |
| trash | 5 |  | 5.2.5(git) | Zed uses git fork 5.2.5 (zed-industries); `trash.workspace` would resolve to fork (git source in Zed) |
| tree-sitter-bash | 0.25.1 | 0.25.1 | 0.25.1 |  |
| tree-sitter-cpp | 0.23.4 |  git@5cb9b693 | 0.23.4(git) | (git source in Zed) |
| tree-sitter-go | 0.25.0 |  git@6862a49e | 0.25.0(git) | (git source in Zed) |
| tree-sitter-html | 0.23.2 | 0.23 | 0.23.2 |  |
| tree-sitter-json | 0.24.8 | 0.24 | 0.24.8 |  |
| tree-sitter-language | 0.1 |  | 0.1.8(git) | Zed patches this to git 0.1.8 via [patch.crates-io]; OpenIDEA locks 0.1.9 (see section 2a). (git source in Zed) |
| tree-sitter-python | 0.25.0 | 0.25 | 0.25.0 |  |
| tree-sitter-ruby | 0.23.1 | 0.23 | 0.23.1 |  |
| tree-sitter-rust | 0.24.2 | 0.24.2 | 0.24.2 |  |
| tree-sitter-typescript | 0.23.2 |  git@e2c53597 | 0.23.2(git) | (git source in Zed) |
| tree-sitter-yaml | 0.7.2 | 0.7.2 | 0.7.2 |  |
| unicode-segmentation | 1 | 1.10 | 1.13.3 |  |
| url | 2 | 2.2 | 2.5.9 |  |
| uuid | 1 [v4] | 1.1 [serde] | 1.18.1 | Zed ws [serde]; ide-* want v4 per crate. |
| which | 8 | 8 | 8.0.5 | ok |
| windows | 0.62 [Win32_Foundation,Win32_Graphics_Gdi,Win32_System_Com,Win32_Syste... | 0.62 [Win32_Foundation,Win32_Graphics_Gdi,Win32_Security,Win | 0.56.0, 0.58.0, 0.61.3, 0.62.2 | Zed ws 0.62; unify features |
| windows-core | 0.62 | 0.62 | 0.56.0, 0.58.0, 0.61.2, 0.62.2 |  |
| windows-sys | 0.61 [Win32_Foundation,Win32_Storage_FileSystem,Win32_System_Console,W... |  | 0.45.0, 0.48.0, 0.52.0, 0.59.0, 0.60.2, 0.61.2 |  |
| zeroize | 1 | 1.8 | 1.9.2 | ok |

## 6. Duplicated Zed capabilities

| OpenIDEA crate | Capability | Zed crate(s) already covering it | Recommendation |
|---|---|---|---|
| ide-lsp | LSP client / server lifecycle, document sync | crates/lsp (+ crates/project lsp_store, language, language_extension, lsp_command_selector) | Do not vendor as a second LSP stack; keep only IDE-specific bits (tools installer, SDK->server config) over Zed `lsp`. Uses lsp-types 0.97 vs Zed fork 0.95.1. |
| ide-jsonrpc | Content-Length JSON-RPC peer for LSP/DAP | transport inside crates/lsp and crates/dap (and crates/rpc) | Redundant if ide-lsp/ide-dap are dropped; ide-host remote server also uses it. |
| ide-dap, ide-jdwp | Debug adapter protocol client, breakpoints, threads, variables | crates/dap, crates/dap_adapters, crates/debugger_ui, crates/debugger_tools, crates/debug_adapter_extension, dap-types fork | ide-dap duplicates Zed DAP; ide-jdwp/jvm-attach/jvm-inspect/heap/streams (JVM Memory, Stream Debugger) are new capability with no Zed equivalent. |
| ide-vcs | Git: gitoxide reads, git CLI writes | crates/git, crates/git_ui, crates/git_ui_core, crates/git_hosting_providers, crates/buffer_diff | Real overlap; gix 0.90 is new to the graph. Keep ide-vcs only for features Zed lacks (shelves, log graph) or port onto `git` crate. |
| ide-github | GitHub PRs via gh CLI | crates/git_hosting_providers (+ git_ui) | Partial overlap. |
| ide-svn, ide-p4 | Subversion, Perforce | none | New capability. |
| ide-terminal | PTY terminal sessions (portable-pty) | crates/terminal, crates/terminal_view (alacritty_terminal fork) | Duplicate; ide-run/ide-dap/ide-core also depend on portable-pty. Route through Zed `terminal` / `task`. |
| ide-text | Rope documents, change sets, UTF-16 coordinates | crates/rope, crates/text, crates/multi_buffer | Duplicate data structure (ropey vs Zed rope). |
| ide-vfs | File listing, load/save with encoding detection, watching | crates/fs, crates/worktree, crates/encoding_selector, crates/file_content | Duplicate (notify watcher + gix dirwalk + ignore). |
| ide-search | Find/Replace in files (ripgrep crates) | crates/search, crates/project (project search), crates/fuzzy | Duplicate; grep-* crates only used here. |
| ide-index | Project file/symbol index (redb + nucleo) | crates/fuzzy, crates/fuzzy_nucleo, crates/file_finder, crates/project_symbols, crates/db (sqlez) | Overlap for Search Everywhere; keep if its persistent symbol index is wanted. |
| ide-language, ide-syntax, ide-analysis | Language registry, tree-sitter outline/folding/tags, structural search | crates/language, crates/language_core, crates/language_detection, crates/languages, crates/grammars, crates/outline, crates/outline_panel, crates/language_extension | Overlap (registry via languages/*.toml vs Zed languages + extensions). ide-analysis (duplicates, structural replace) is new. |
| ide-workspace | Project model, open docs, settings layering, session, local history | crates/workspace, crates/settings, crates/session, crates/recent_projects, crates/project | Overlap except local history. |
| ide-core | Shared ids, events, errors, settings | crates/settings, crates/util, crates/paths, crates/collections | Shared vocabulary only; drag its specta/tauri-shaped events out. |
| ide-host, ide-remote, ide-ssh | IDE backend JSON-RPC server for remote dev; SSH, SFTP deployment | crates/remote, crates/remote_connection, crates/remote_server, crates/rpc, crates/proto, crates/askpass, crates/dev_container | Overlap on remote dev and dev containers; SFTP deployment mappings and FTP are new. |
| ide-ai | AI model services and protocol clients | crates/language_model, crates/language_models, crates/open_ai, crates/google_ai, crates/ollama, crates/open_router, crates/bedrock, crates/mistral, crates/deepseek | Duplicate provider clients. |
| ide-agent | Coding agents over ACP, worktrees | crates/agent, crates/agent_servers, crates/acp_thread, crates/agent_ui | Duplicate (ACP client). |
| ide-mcp | IDE as MCP server (Streamable HTTP) | crates/context_server (MCP client), crates/acp_tools | Zed is an MCP client only; the server side is new. |
| ide-plugin, ide-extension | Wasm plugin runtime and manifest/registry | crates/extension_host (wasmtime component), crates/extension, crates/extension_api, crates/extensions_ui | Duplicate runtime; wasmtime 51 vs 48 and a second WIT world. |
| ide-notebook | Native notebooks and Jupyter kernels | crates/repl (jupyter-protocol, nbformat, jupyter-zmq-client 3) | Overlap. |
| ide-run, ide-build, ide-sdk, ide-tools, ide-scaffold | Run configs, Maven/Gradle, toolchains, LS/DAP installers, project generators | crates/task, crates/tasks_ui, crates/toolchain_selector, crates/node_runtime, crates/github_releases, language adapters (languages), crates/project (toolchains) | Partial overlap (tasks, toolchain discovery, LS download); Maven/Gradle/scaffold new. |
| ide-http | HTTP client for .http files | crates/http_client, crates/reqwest_client (transport only) | Transport duplicate; .http request files, environments are new. |
| ide-clipboard, ide-fonts, ide-drag-out | OS clipboard files, installed fonts, OS drag out | crates/gpui platform layers (clipboard, text system font enumeration) | Partial; file-list clipboard and drag-out are not in GPUI. |
| ide-cli | `openidea` CLI and PATH install | crates/cli, crates/install_cli | Duplicate of Zed cli. |
| ide-db | Database tools (sqlx, tiberius, oracledb) | crates/db, crates/sqlez (internal sqlite only) | New capability, but see sqlx conflict. |
| ide-pair | Phone pairing over iroh | none | New. |
| ide-web, ide-spell, ide-docker, ide-flutter, ide-android, ide-coverage, ide-profiler, ide-jvm-*, ide-heap, ide-streams, ide-command | Built-in web server, spelling, Docker, Flutter, Android logcat, coverage, profiler, JVM tooling, backend command macro | none (ide-command targets Tauri adapters: not needed in Zed) | New; ide-command is a proc macro generating tauri-specta glue and can be left out. |

## 7. Edition, toolchain and workspace settings

| Item | OpenIDEA | Zed (oneide) |
|---|---|---|
| Edition | 2024 (`[workspace.package]`) | 2024 (`[workspace.package]`, Cargo.toml line 267) |
| rust-version (MSRV) | 1.96 (`[workspace.package]`) | not set |
| Toolchain | no rust-toolchain.toml; mise.toml pins rust 1.100.0 | rust-toolchain.toml channel 1.100.0 (rustfmt, clippy, rust-analyzer, rust-src; targets wasm32-wasip2, wasm32-unknown-unknown, x86_64-unknown-linux-musl) |
| Resolver | 3 | 2 (explicit; resolver is a root-level setting so Zed's applies) |
| Workspace members | `crates/*`, src-tauri, mobile; excludes sdk, plugins, vendor | explicit member list (each vendored crate must be added) |
| Profiles | dev opt-level 0, deps 2, release lto thin, panic unwind, strip debuginfo | own profiles (wasmtime opt-level 3 etc.); OpenIDEA profile settings do not carry over |
| [patch] | `tauri-plugin-mcp-bridge` (path vendor/) only | crates.io patches: tree-sitter-language, async-process, windows-capture, calloop, livekit, libwebrtc, notify, notify-types, webrtc-sys (all git) |

Edition and toolchain are compatible: both 2024 on Rust 1.100.0. No MSRV problem.

## 8. Other vendoring hazards seen while auditing

- **Paths escaping crate dirs** (break when crates move): `ide-language/src/registry.rs` and `ide-dap` `include_str!("../../../languages/*.toml")`; `ide-host` `include_str!("../../../../wit/providers.wit")` and `../../../../../src/platform/locales/text/{en,zh}.json`; `ide-plugin` binds `wit/` at the repo root; `ide-language/build.rs` and `ide-syntax/build.rs` read `<workspace>/Cargo.lock`, `languages/`, `queries/` (workspace = manifest/../..), `ide-host/src/bin/openidea-plugin` references `sdk/rust`; `ide-build` tests use `java/java-build/*.jar`; `generators/` for ide-scaffold. Keep the same relative layout (`crates/ide-*` plus top-level `languages/`, `wit/`, etc.) or rewrite those paths.
- **`links` keys**: tree-sitter, libsqlite3-sys are the two real blockers. `ring`, `aws-lc-sys` have identical versions in both locks (no clash). `rquickjs-sys` and `gtk` sys crates are new additions only. Not checked in detail: `links` of crates only present in OpenIDEA (iroh stack, russh), because the registry copies are not on disk.
- **Lockfile**: Zed Cargo.lock will need to be regenerated and re-vetted; OpenIDEA locked many crates newer than Zed (e.g. libc 0.2.191 vs 0.2.186, serde_json 1.0.157 vs 1.0.154, regex 1.13.1 vs 1.12.3, rayon 1.12.0 vs 1.11.0, uuid 1.28.0 vs 1.18.1, url, tempfile equal). All are within caret ranges, so only `cargo update -p` is needed where a higher minimum is demanded (zip, tree-sitter-c, tree-sitter-elixir).
- **Cargo.toml spellings**: one `specta = "=2.0.0-rc.25"` exact pin; `oracledb =26.0.0-beta.5` and `rsa 0.10.0-rc.18` prerelease pins (rsa accepted by Zed 0.10.0).
