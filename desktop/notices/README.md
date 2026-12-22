# Third-party notices

`THIRD-PARTY-NOTICES.txt` in the repo root is built into the app (Settings, About,
*Licences*). Make it again when dependencies change, from the repo root:

```
cargo install cargo-about --locked --features cli
cargo about generate -c desktop/notices/about.toml -m desktop/Cargo.toml desktop/notices/notices.hbs -o target/crates.txt
cat desktop/notices/header.txt target/crates.txt | tr -d '\r' | cat -s > THIRD-PARTY-NOTICES.txt
```

- `header.txt`: parts that are not Rust crates (font, icons, styles, WebView2 loader). Edit by hand.
- `about.toml`: the licences we accept. The command fails on any other one.
