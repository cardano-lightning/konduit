self: {
  lib,
  config,
  pkgs,
  ...
}: let
  inherit (lib) mkOption types mapAttrs';

  konduitServerOptions = {name, ...}: {
    options = {
      domain = mkOption {
        type = types.str;
        default = name;
        description = "The domain to host the konduit server";
      };

      env-file = mkOption {
        type = types.path;
        description = "An env file containing the konduit server configuration";
      };

      useSSL = mkOption {
        type = types.bool;
        default = true;
        description = "Whether to use SSL for the server";
      };

      flake = mkOption {
        type = types.attrs;
        default = self;
        description = "A Nix Flake for the konduit server application";
      };
    };
  };

  cfg = config.konduit-servers;
in {
  options = {
    konduit-servers = mkOption {
      type = types.attrsOf (types.submodule konduitServerOptions);
      default = {};
      description = "Konduit servers to run";
    };
  };
  config = {
    http-services.proxied-services =
      mapAttrs'
      (name: konduit-server: let
        # pkgs is the guest's package set, so its system is the guest's
        # architecture.
        flakePkgs = konduit-server.flake.packages.${pkgs.system};
      in {
        name = "konduit-server-${name}";
        value = {
          inherit (konduit-server) domain;
          systemdConfig = port: {
            description = "Konduit server (${name})";
            serviceConfig = {
              ExecSearchPath = "${flakePkgs.konduit-server}/bin";
              DynamicUser = true;
              PrivateTmp = true;
              # The rest of the config (signing key, host address, cardano, fx) as
              # KONDUIT_SERVER_* in the env file.
              EnvironmentFile = "${konduit-server.env-file}";
              Environment = [
                "KONDUIT_SERVER_DB__PATH=/var/lib/konduit-server-${name}/db"
                "KONDUIT_SERVER_LISTEN=127.0.0.1:${toString port}"
              ];
              ExecStart = "konduit-server serve";
              StateDirectory = "konduit-server-${name}";
              RuntimeDirectory = "konduit-server-${name}";
            };
          };
        };
      })
      cfg;
  };
}
