{
  description = "odango — a stylish, feature-rich, lightning-fast terminal emulator written in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system:
        f (import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        }));

      # rust-toolchain.toml で日付を固定した nightly (devShell とパッケージで共通)
      mkToolchain = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      # winit / GPU が実行時に dlopen するライブラリ (Linux)
      runtimeLibs = pkgs: with pkgs; lib.optionals stdenv.hostPlatform.isLinux [
        wayland
        libxkbcommon
        vulkan-loader
        libGL
        libx11
        libxcursor
        libxi
        libxrandr
        fontconfig
        freetype
      ];
    in
    {
      devShells = forAllSystems (pkgs:
        let
          toolchain = mkToolchain pkgs;
          libs = runtimeLibs pkgs;
        in
        {
          default = pkgs.mkShell ({
            packages = [
              toolchain
              pkgs.pkg-config
              pkgs.cargo-nextest
              pkgs.cargo-watch
              pkgs.cargo-flamegraph
              pkgs.cargo-show-asm
              pkgs.cargo-pgo
              pkgs.hyperfine
              pkgs.vtebench
            ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.mold
              pkgs.vulkan-tools
              pkgs.perf
              pkgs.llvmPackages.bolt
            ];

            buildInputs = libs;

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath libs;
            RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";
          } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            # 開発時のみ mold でリンク高速化 (nix build には影響させない)
            CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
            CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
          });
        });

      packages = forAllSystems (pkgs:
        let
          toolchain = mkToolchain pkgs;
          rustPlatform = pkgs.makeRustPlatform { cargo = toolchain; rustc = toolchain; };

          # -Z build-std 用: 自分の依存クレートと std の依存クレートをまとめて vendor する
          cargoDeps = pkgs.symlinkJoin {
            name = "cargo-vendor-dir"; # cargoSetupHook が期待する名前
            paths = [
              (rustPlatform.importCargoLock { lockFile = ./Cargo.lock; })
              # std の Cargo.lock のコピー (nix/update-std-lock.sh で更新。checks.std-lock で一致を検査)
              (rustPlatform.importCargoLock { lockFile = ./nix/std-Cargo.lock; })
            ];
          };

          mkOdango = { pname ? "odango", rustflags ? [ ], buildStd ? true, extra ? { } }:
            rustPlatform.buildRustPackage ({
              inherit pname cargoDeps;
              version = "0.1.0";
              src = ./.;

              # std も含めて全体を LTO・最適化する
              cargoBuildFlags = pkgs.lib.optionals buildStd [ "-Z" "build-std=std,panic_abort" ];
              env.RUSTFLAGS = builtins.concatStringsSep " " rustflags;
              doCheck = false; # テストは devShell / CI の cargo nextest で回す

              nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper ];
              buildInputs = runtimeLibs pkgs;
              postFixup = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                wrapProgram $out/bin/odango \
                  --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath (runtimeLibs pkgs)}
              '' + ''
                # モジュールの例 (home-manager の programs.odango.modules.<名前>.source から参照できる)
                mkdir -p $out/share/odango
                cp -r ${./examples/modules} $out/share/odango/modules
                # terminfo (xterm-odango): プロファイルの share/terminfo から見つかるように
                install -Dm644 ${./crates/odango-pty/terminfo/x/xterm-odango} $out/share/terminfo/x/xterm-odango
              '';
              meta = {
                description = "A stylish, feature-rich, lightning-fast terminal emulator";
                license = pkgs.lib.licenses.gpl3Only;
                mainProgram = "odango";
              };
            } // extra);

          # PGO の 1 段目: 計測用バイナリ (profiler_builtins が要るので build-std なし)
          instrumented = mkOdango {
            pname = "odango-instrumented";
            buildStd = false;
            rustflags = [ "-C" "profile-generate=/build/pgo" ];
          };
          # 計測用バイナリに代表的な負荷 (odango --pgo-workload) を流してプロファイルを作る
          profdata = pkgs.runCommand "odango.profdata" { } ''
            LLVM_PROFILE_FILE=$TMPDIR/raw/odango-%p.profraw \
              ${instrumented}/bin/odango --pgo-workload
            ${toolchain}/lib/rustlib/${pkgs.stdenv.hostPlatform.rust.rustcTarget}/bin/llvm-profdata \
              merge -o $out $TMPDIR/raw
          '';
        in
        {
          # 配布用: SIMD は実行時に CPU を判定して選ぶ
          default = mkOdango { };
          # ビルドしたマシンの CPU 専用 (AVX2 / AVX-512 などを無条件に使う)
          native = mkOdango {
            pname = "odango-native";
            rustflags = [ "-C" "target-cpu=native" ];
          };
        } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          # PGO + BOLT: プロファイルで最適化してから、同じ負荷でコード配置を並べ替える
          pgo = mkOdango {
            pname = "odango-pgo";
            rustflags = [ "-C" "profile-use=${profdata}" "-C" "link-arg=-Wl,--emit-relocs" ];
            extra = {
              # BOLT は関数のシンボルと再配置情報を使う (strip は BOLT の後に Nix がする)
              CARGO_PROFILE_RELEASE_STRIP = "false";
              nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper pkgs.llvmPackages.bolt ];
              postInstall = ''
                bin=$out/bin/odango
                llvm-bolt $bin -instrument -o $TMPDIR/odango-inst \
                  --instrumentation-file=$TMPDIR/bolt.fdata
                $TMPDIR/odango-inst --pgo-workload
                llvm-bolt $bin -o $TMPDIR/odango-bolt -data=$TMPDIR/bolt.fdata \
                  -reorder-blocks=ext-tsp -reorder-functions=cdsort \
                  -split-functions -split-all-cold -icf=all -use-old-text -align-text=4096
                strip --strip-all -o $bin $TMPDIR/odango-bolt
              '';
            };
          };
        });

      checks = forAllSystems (pkgs: {
        # nix/std-Cargo.lock が toolchain 同梱のものと一致しているか
        std-lock = pkgs.runCommand "check-std-lock" { } ''
          if ! diff -q ${./nix/std-Cargo.lock} \
              ${mkToolchain pkgs}/lib/rustlib/src/rust/library/Cargo.lock; then
            echo "nix/std-Cargo.lock is stale: run nix/update-std-lock.sh" >&2
            exit 1
          fi
          touch $out
        '';
        build = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        # home-manager モジュールを、home-manager の代わりの最小限のオプションで評価して中身を確かめる
        hm-module =
          let
            lib = pkgs.lib;
            eval = lib.evalModules {
              modules = [
                self.homeModules.default
                {
                  options.home.packages = lib.mkOption { type = lib.types.listOf lib.types.package; default = [ ]; };
                  options.assertions = lib.mkOption { type = lib.types.listOf lib.types.unspecified; default = [ ]; };
                  options.xdg.configFile = lib.mkOption {
                    type = lib.types.attrsOf (lib.types.submodule { options.source = lib.mkOption { type = lib.types.path; }; });
                    default = { };
                  };
                  options.systemd.user.services = lib.mkOption { type = lib.types.attrsOf lib.types.unspecified; default = { }; };
                  config._module.args.pkgs = pkgs;
                  config.programs.odango = {
                    enable = true;
                    package = null;
                    settings = { keybindings = "tmux"; keys."ctrl+b g" = "git.lazygit"; };
                    modules.git = {
                      source = ./examples/modules/git;
                      run = "python3 main.py";
                      events = [ "focus_changed" ];
                      actions.lazygit = "Open lazygit";
                    };
                    modules.hello = {
                      run = [ "./hello" ];
                      actions.hi = "Say hi";
                      files.hello.text = "#!/bin/sh\nread l; read l\n";
                    };
                    modules.off = { enable = false; run = "x"; };
                  };
                }
              ];
            };
            files = eval.config.xdg.configFile;
            failed = builtins.filter (a: !a.assertion) eval.config.assertions;
            # prewarm.atLogin: a user service that starts `odango --standby`
            prewarm = lib.evalModules {
              modules = [
                self.homeModules.default
                {
                  options.home.packages = lib.mkOption { type = lib.types.listOf lib.types.package; default = [ ]; };
                  options.assertions = lib.mkOption { type = lib.types.listOf lib.types.unspecified; default = [ ]; };
                  options.xdg.configFile = lib.mkOption { type = lib.types.attrsOf lib.types.unspecified; default = { }; };
                  options.systemd.user.services = lib.mkOption { type = lib.types.attrsOf lib.types.unspecified; default = { }; };
                  config._module.args.pkgs = pkgs;
                  config.programs.odango = {
                    enable = true;
                    package = pkgs.writeShellScriptBin "odango" "";
                    prewarm.atLogin = true;
                  };
                }
              ];
            };
            service = prewarm.config.systemd.user.services.odango-prewarm;
          in
          assert failed == [ ];
          assert !(files ? "odango/modules/off");
          assert builtins.filter (a: !a.assertion) prewarm.config.assertions == [ ];
          assert lib.hasSuffix "/bin/odango --standby" service.Service.ExecStart;
          assert lib.hasInfix "KillMode=process" service.Service.ExecStart;
          assert service.Install.WantedBy == [ "graphical-session.target" ];
          pkgs.runCommand "check-hm-module" { } ''
            grep -qx 'keybindings = "tmux"' ${files."odango/config.toml".source}
            git=${files."odango/modules/git".source}
            test -f $git/main.py
            grep -q 'events = \["focus_changed"\]' $git/module.toml
            grep -q 'lazygit = "Open lazygit"' $git/module.toml
            hello=${files."odango/modules/hello".source}
            test -x $hello/hello
            grep -q 'run = \["./hello"\]' $hello/module.toml
            touch $out
          '';
      });

      # home-manager モジュール: programs.odango (nix/hm-module.nix)
      homeModules.default = import ./nix/hm-module.nix self;
      homeManagerModules.default = self.homeModules.default;

      formatter = forAllSystems (pkgs: pkgs.nixfmt-rfc-style);
    };
}
