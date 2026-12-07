# The konduit backend (packages/konduit/server).
#
# The server reads its config with konduit-config: TOML layers, then env
# under KONDUIT_SERVER_ (`__` between nested keys). This module writes
# `settings` as the first layer, then adds `configFiles`, then the env:
# `environment`, and `environmentFile` last of all (systemd reads it after
# Environment=).
#
# Not in `settings` on purpose: the signing key (also the administrating
# wallet) and the host address. Keep them out of the store, either in
# `environmentFile` (KONDUIT_SERVER_SIGNING_KEY, KONDUIT_SERVER_HOST_ADDRESS)
# or in a `configFiles` layer that refers to a key file
# (`signing_key_file = "/run/secrets/adaptor.key"`).
{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.services.konduit-server;
  inherit (lib) escapeShellArgs mkEnableOption mkIf mkOption types;

  toml = pkgs.formats.toml {};
  settingsFile = toml.generate "konduit-server.toml" cfg.settings;
in {
  options.services.konduit-server = {
    enable = mkEnableOption "the konduit backend server";

    settings = mkOption {
      inherit (toml) type;
      default = {};
      example = {
        listen = "0.0.0.0:5663";
        cardano = {
          backend = "node";
          socket = "/run/cardano-node/node.socket";
          network_magic = 1;
        };
        fx = {
          source = "binance";
          every = "10m";
        };
      };
      description = ''
        The server's config (packages/konduit/server/src/config.rs), as the
        first TOML layer. `listen` and `db.path` default to this module's.
      '';
    };

    configFiles = mkOption {
      type = types.listOf types.path;
      default = [];
      description = ''
        More TOML layers, after `settings`, each over the ones before. For
        what should not be in the store, e.g. a layer with `_file` refs.
      '';
    };

    environment = mkOption {
      type = types.attrsOf types.str;
      default = {};
      description = "Extra environment, e.g. KONDUIT_SERVER_* overrides.";
    };

    environmentFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      example = "/mnt/konduit/server.env";
      description = ''
        File with environment variables, read just before the server starts.
        Wins over everything else. This is where the signing key and host
        address can live.
      '';
    };

    logLevel = mkOption {
      type = types.str;
      default = "info";
      description = "tracing filter, passed as RUST_LOG.";
    };

    openFirewall = mkOption {
      type = types.bool;
      default = false;
      description = "Open `port` in the firewall.";
    };

    package = mkOption {
      type = types.package;
      description = "Package providing bin/konduit-server.";
    };

    port = mkOption {
      type = types.port;
      default = 5663;
      description = "Port the server listens on: `listen`'s default, and the firewall's.";
    };

    socketGroup = mkOption {
      type = types.str;
      default = "cardano-node";
      description = "Group that may connect to the node socket. The server user is added to it.";
    };

    user = mkOption {
      type = types.str;
      default = "konduit-server";
      description = "User running the server.";
    };
  };

  config = mkIf cfg.enable {
    services.konduit-server.settings = {
      listen = lib.mkDefault "127.0.0.1:${toString cfg.port}";
      # systemd creates and owns /var/lib/konduit-server.
      db.path = lib.mkDefault "/var/lib/konduit-server/konduit-server.db";
    };

    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.user;
      extraGroups = [cfg.socketGroup];
    };
    users.groups.${cfg.user} = {};

    networking.firewall.allowedTCPPorts = mkIf cfg.openFirewall [cfg.port];

    systemd.services.konduit-server = {
      description = "Konduit backend server";
      wantedBy = ["multi-user.target"];
      after = ["network-online.target"];
      wants = ["network-online.target"];
      unitConfig.StartLimitIntervalSec = 0;
      serviceConfig = {
        User = cfg.user;
        Group = cfg.user;
        SupplementaryGroups = [cfg.socketGroup];
        StateDirectory = "konduit-server";
        Restart = "always";
        RestartSteps = 10;
        RestartMaxDelaySec = "1h";
        Environment = {RUST_LOG = cfg.logLevel;} // cfg.environment;
        EnvironmentFile = mkIf (cfg.environmentFile != null) cfg.environmentFile;
        ExecStart = escapeShellArgs (
          ["${cfg.package}/bin/konduit-server" "--config" settingsFile]
          ++ lib.concatMap (file: ["--config" file]) cfg.configFiles
          ++ ["serve"]
        );
      };
    };
  };
}
