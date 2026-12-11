# home-manager module: `programs.odango` (flake output `homeModules.default`).
#
#   programs.odango = {
#     enable = true;
#     settings = {                      # config.toml, as Nix
#       font_family = "HackGen Console NF";
#       keybindings = "tmux";
#       keys."ctrl+b g" = "git.lazygit";
#       enable_modules = true;          # modules are off unless this is set
#     };
#     modules.git = {                   # modules/git (docs/DESIGN.md §8.11)
#       source = "${config.programs.odango.package}/share/odango/modules/git";
#       run = "${pkgs.python3}/bin/python3 main.py";
#       events = [ "focus_changed" "command_finished" ];
#       actions.lazygit = "Open lazygit";
#     };
#   };
#
# Installing a module does not allow it: the window asks the first time it
# sees the module, and again when its files change (docs/DESIGN.md §8.16).
# A rebuild that leaves a module's files as they were does not ask again.
#
# Files in the Nix store are read-only: with `settings`, `odango settings`
# shows the values but cannot save them (and says so).
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.programs.odango;
  toml = pkgs.formats.toml { };
  events = [
    "command_finished"
    "pane_opened"
    "pane_closed"
    "focus_changed"
    "bell"
  ];

  fileType = types.submodule {
    options = {
      text = mkOption {
        type = types.nullOr types.lines;
        default = null;
        description = "Contents of the file.";
      };
      source = mkOption {
        type = types.nullOr types.path;
        default = null;
        description = "File to copy.";
      };
    };
  };

  moduleType = types.submodule {
    options = {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = "Install this module.";
      };
      source = mkOption {
        type = types.nullOr types.path;
        default = null;
        description = ''
          A module directory to copy (its program, and its module.toml unless
          `run` is set here).
        '';
      };
      run = mkOption {
        type = types.nullOr (types.either types.str (types.listOf types.str));
        default = null;
        example = lib.literalExpression ''"''${pkgs.python3}/bin/python3 main.py"'';
        description = ''
          How to start the module: a shell command line, or the program and its
          arguments. Setting it writes module.toml from the options here.
        '';
      };
      start = mkOption {
        type = types.enum [
          "lazy"
          "startup"
        ];
        default = "lazy";
        description = "Start on first use, or with the window (event subscribers always do).";
      };
      events = mkOption {
        type = types.listOf (types.enum events);
        default = [ ];
        description = "Events to receive.";
      };
      actions = mkOption {
        type = types.attrsOf types.str;
        default = { };
        example = {
          lazygit = "Open lazygit";
        };
        description = ''Actions (name = title), bindable as "<module>.<name>".'';
      };
      files = mkOption {
        type = types.attrsOf fileType;
        default = { };
        example = lib.literalExpression ''{ "main.py".source = ./main.py; }'';
        description = "More files in the module's directory (made executable).";
      };
    };
  };

  manifest =
    m:
    toml.generate "module.toml" (
      {
        inherit (m) run start events;
      }
      // lib.optionalAttrs (m.actions != { }) { inherit (m) actions; }
    );

  moduleDir =
    name: m:
    pkgs.runCommand "odango-module-${name}" { } ''
      mkdir -p $out
      ${lib.optionalString (m.source != null) ''
        cp -rL ${m.source}/. $out/
        chmod -R u+w $out
      ''}
      ${lib.optionalString (m.run != null) "cp ${manifest m} $out/module.toml"}
      ${lib.concatStrings (
        lib.mapAttrsToList (
          file: f:
          let
            src = if f.source != null then f.source else pkgs.writeText (baseNameOf file) f.text;
          in
          ''
            mkdir -p "$(dirname "$out/"${lib.escapeShellArg file})"
            cp ${src} "$out/"${lib.escapeShellArg file}
            chmod +x "$out/"${lib.escapeShellArg file}
          ''
        ) m.files
      )}
      if [ ! -f $out/module.toml ]; then
        echo "odango module ${name}: no module.toml (set run, or a source that has one)" >&2
        exit 1
      fi
    '';

  enabled = lib.filterAttrs (_: m: m.enable) cfg.modules;
in
{
  options.programs.odango = {
    enable = lib.mkEnableOption "odango, a terminal emulator";

    package = mkOption {
      type = types.nullOr types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "odango.packages.\${system}.default";
      description = "The odango package (null: do not install one).";
    };

    settings = mkOption {
      type = toml.type;
      default = { };
      example = lib.literalExpression ''
        {
          theme = "Catppuccin Mocha";
          font_family = "HackGen Console NF";
          keybindings = "tmux";
          keys."ctrl+b g" = "git.lazygit";
        }
      '';
      description = "config.toml as Nix (see `odango settings` for the keys). Empty: not managed.";
    };

    modules = mkOption {
      type = types.attrsOf moduleType;
      default = { };
      description = "Modules, installed as ~/.config/odango/modules/<name>.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = lib.mapAttrsToList (name: m: {
      assertion = builtins.match "[a-z0-9_-]+" name != null;
      message = "programs.odango.modules.${name}: names are a-z, 0-9, _ and -";
    }) cfg.modules
    ++ lib.concatLists (
      lib.mapAttrsToList (
        name: m:
        lib.mapAttrsToList (file: f: {
          assertion = (f.text == null) != (f.source == null);
          message = "programs.odango.modules.${name}.files.${file}: set one of text and source";
        }) m.files
      ) cfg.modules
    );

    home.packages = lib.optional (cfg.package != null) cfg.package;

    xdg.configFile = lib.mkMerge [
      (lib.mkIf (cfg.settings != { }) {
        "odango/config.toml".source = toml.generate "odango-config.toml" cfg.settings;
      })
      (lib.mapAttrs' (
        name: m: lib.nameValuePair "odango/modules/${name}" { source = moduleDir name m; }
      ) enabled)
    ];
  };
}
