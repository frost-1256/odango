# odango 🍡

Rust 製の、お洒落でリッチ、しかも光のように速いターミナルエミュレータ (開発初期)。
WezTerm / Ghostty 級の機能 (タブ・分割・セッション・シェル統合・画像表示など) と、Alacritty 以上の速さの両立を目指します。

構想は [docs/DESIGN.md](docs/DESIGN.md) を参照。

## 開発環境

Nix (flakes 有効) が必要です。

```sh
direnv allow   # または: nix develop
cargo run --release
```

現在はプロトタイプ段階です (シェルが動き、日本語・絵文字・True Color を表示できます)。
状況と計測結果は [docs/DESIGN.md §8.1](docs/DESIGN.md) を参照。

パッケージとしてビルドする場合:

```sh
nix build && ./result/bin/odango
```

## ライセンス

[GPL-3.0-only](LICENSE)
