{
  description = "Konduit local Amaru devnet (Linux x86-64)";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/34ab99075ac4f7e40cf037eef32cb1c360bb85e9";

  outputs = {nixpkgs, ...}: let
    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
    # Match subbit-xyz bump-stack, stack/assets.json.
    release = name: url: sha256: member:
      pkgs.stdenv.mkDerivation {
        inherit name;
        src = pkgs.fetchurl {inherit url sha256;};
        dontUnpack = true;
        nativeBuildInputs = [pkgs.autoPatchelfHook];
        buildInputs = [pkgs.stdenv.cc.cc.lib pkgs.openssl pkgs.zlib];
        installPhase = ''
          mkdir -p "$out/bin"
          ${
            if member == null
            then ''install -m755 "$src" "$out/bin/${name}"''
            else ''tar -xOzf "$src" ${member} > "$out/bin/${name}"; chmod 755 "$out/bin/${name}"''
          }
        '';
      };
    amaru =
      release "amaru"
      "https://github.com/pragma-org/amaru/releases/download/v10.11.20261210/amaru-10.11.20261210-linux-x86_64.tar.gz"
      "578718bbb7677f2c33c61981c61095b4b6d7f05486a4702541c32bc8787c5c61"
      "amaru-10.11.20261210-linux-x86_64/bin/amaru";
    amaru-seed =
      release "amaru-seed"
      "https://github.com/kompact-io/amaru-seed/releases/download/v0.1.1/amaru-seed-linux-x86_64"
      "5bddaaf288680dbbeb283149665857348162ad573413266ac0795efc18898590"
      null;
    floe =
      release "floe"
      "https://github.com/kompact-io/floe/releases/download/v0.1.2/floe-0.1.2-linux-x86_64.tar.gz"
      "01aaa5b8a24d78eca187a72603d7af8dbb6067987d2d2b04adbf5eda89cbfb8d"
      "floe-0.1.2-linux-x86_64/bin/floe";
    process-compose-dev-env = pkgs.writeShellApplication {
      name = "process-compose-dev-env";
      runtimeInputs = [pkgs.process-compose pkgs.coreutils];
      text = ''
        cd "$ROOT_DIR"
        umask 077
        mkdir -p "$RUN_DIR"
        RUN_DIR="$(realpath "$RUN_DIR")"
        export RUN_DIR
        bash flake/light/scripts/konduit.sh build
        # Show the dashboard by default, even if the caller disabled it globally.
        # Explicit process-compose flags such as -D and --tui=false still work.
        unset PC_DISABLE_TUI
        exec process-compose up -f "$PROCESS_COMPOSE_YAML" -L "$RUN_DIR/process-compose.log" "$@"
      '';
    };
  in {
    packages.${system} = {inherit amaru amaru-seed floe process-compose-dev-env;};
    devShells.${system}.default = pkgs.mkShell {
      packages = with pkgs; [
        amaru
        amaru-seed
        floe
        process-compose-dev-env
        process-compose
        git
        jq
        curl
        coreutils
        cmake
        nasm
        pkg-config
        openssl
        python3
      ];
      shellHook = ''
        export ROOT_DIR="$(git rev-parse --show-toplevel)"
        export RUN_DIR="''${KONDUIT_LIGHT_RUN_DIR:-$ROOT_DIR/.run/light}"
        export PROCESS_COMPOSE_YAML="$ROOT_DIR/flake/light/process-compose.yaml"
        export PC_PORT_NUM="''${KONDUIT_LIGHT_PC_PORT:-8101}"
        export LIGHT_PEER=127.0.0.1:18420 LIGHT_SUBMIT=127.0.0.1:18421
        export LIGHT_GRPC=127.0.0.1:18422 LIGHT_HTTP=127.0.0.1:18423 LIGHT_METRICS=127.0.0.1:18424
        export KONDUIT_SERVER_GATEWAY_PORT=5673 KONDUIT_SERVER_MERCHANT_PORT=5674
        export KONDUIT_LIGHT_RESOURCE_PORT="''${KONDUIT_LIGHT_RESOURCE_PORT:-5675}"
        export CARGO_TARGET_DIR="''${KONDUIT_LIGHT_TARGET_DIR:-$ROOT_DIR/target/light}"
      '';
    };
  };
}
