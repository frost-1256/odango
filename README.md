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

## Nix (home-manager)

```nix
# inputs.odango.url = "github:…/odango"; home-manager の imports に inputs.odango.homeModules.default
programs.odango = {
  enable = true;
  settings.keybindings = "tmux";
  settings.enable_modules = true;   # モジュールは既定でオフ。初回はウィンドウで許可を聞かれる
  prewarm.atLogin = true;           # ログイン直後の 1 枚目から数 ms で開く (待機プロセスをセッションと一緒に起動)
  modules.git.source = "${config.programs.odango.package}/share/odango/modules/git";
};
```

設定とモジュールの詳細は `docs/DESIGN.md` の §8.11 (モジュール)、§8.16 (モジュールの許可) と §8.12 (Nix)。
`odango modules` で入っているモジュールと許可の状態を確認できる。
モジュールを書く (エージェントに書かせる) ときの仕様は `docs/MODULES.md`。
例は `examples/modules/` の `git`、`hud`、`rainbow` (虹色のグロー枠、`Ctrl+Alt+R`)、
`dvd` (跳ねる DVD ロゴ、`Ctrl+Alt+D`)、`boom` (打鍵ごとの爆発、`Ctrl+Alt+E`)。

## 起動の速さ (prewarm)

ウィンドウを開くと、次のウィンドウ用の odango が裏で待機します (GPU ドライバとシェルまで用意済み)。
次の `odango` は数 ms でウィンドウとプロンプトが出ます。待機中のプロセスが 1 つ増えるので、
不要なら設定で `prewarm = false`。ログイン直後の 1 枚目から速くするには、niri なら
`spawn-at-startup "odango" "--standby"`、home-manager なら `programs.odango.prewarm.atLogin = true`。
詳細は `docs/DESIGN.md` §8.24。

## TERM

子プロセスには `TERM=xterm-odango` を渡します (terminfo は odango が自分で用意するので、インストールは不要)。
SSH 先には entry がないことが多いので、シェル統合が `ssh` を `TERM=xterm-256color` で起動します。
問題があれば設定で `term = "xterm-256color"` にしてください。詳細は `docs/DESIGN.md` §8.22。

## ライセンス

[GPL-3.0-only](LICENSE)
