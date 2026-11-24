# Lorengine

Ask a question of your local project records and follow the answer back to the passage that supports it. Lorengine’s query stores let a reader inspect where a match came from and recognize when the available material has nothing to say.

## A four-line example

The sample creates an Orchard project with a single outcome file. Its fourth line reads:

> The orchard irrigation pump uses a cobalt valve.

Ask **Orchard irrigation pump** and the JSON results point back to the outcome file and line. Ask **unicorn nebula schedule** against the same store and there are zero hits. Those two queries make a useful first test of retrieval: you know exactly what evidence is available.

## Run it locally

Use Rust 1.94.0 and a C compiler. The locked dependency sources ship in the repository. The commands below build offline with the bundled, patched SQLite. For a system-linked build, omit `--features bundled-sqlite` and install pkg-config and the SQLite development files. Use SQLite 3.54 or a distribution build with the WAL fix when opening databases from others.

```sh
cargo run --offline --locked --features bundled-sqlite --example local_recall
cargo test --offline --locked --features bundled-sqlite --lib
```

The [complete example](examples/local_recall.rs) creates a temporary source tree, builds its campaign query store, prints both answers, and discards the workspace. It uses lexical retrieval and requires no model or personal data.

## Where to go deeper

The CLI and terminal interfaces use the same library. When working with your own records, select the project and configuration paths explicitly. The example verifies the query-store path. The main index, embeddings, and model-backed features require additional configuration and separate end-to-end verification.

The candidate follows release 0.4.0-mb.30. Vendored dependencies retain their individual licenses.

Historical workstation-specific acceptance harnesses are held outside this public source copy. The documented source-built tests remain the supported receiving checks.

Namespace manifest selection uses an explicit argument or `LORENGINE_NAMESPACE_MANIFEST`, then the current home directory plus `ovrin.build.json`. The sample config disables namespace policy and automatic indexing. Configure the static embedding model explicitly before embedding; query-store recall requires no embedding model.

---

**[Explore OVRIN Labs](https://ovrinlabs.ca/)** · [Citium research](https://citium.ovrinlabs.ca/) · [Zavent data tools](https://zaventdata.com/)

[Apache-2.0 license](LICENSE) · [Contributing](CONTRIBUTING.md) · [Report a vulnerability privately](SECURITY.md)
