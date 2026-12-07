{
  cardano-cli,
  cardano-node,
  cardonnay,
  coreutils,
  curl,
  formats,
  jq,
  kupo,
  lib,
  postgresql,
  sqitchPg,
  writeShellApplication,
  writeText,
}: let
  testnet-processes = import ./testnet-processes.nix {
    inherit lib coreutils writeShellApplication writeText formats cardonnay cardano-node cardano-cli;
  };

  # Shell snippet defining `write_env_file FILE REGEX`: writes every exported
  # variable whose name matches REGEX to FILE as sourceable `NAME=value`
  # lines, owner-only since these carry keys, runes and macaroons.
  write-env-file = ''
    write_env_file() {
      local file="$1" re="$2" name
      mkdir -p "$(dirname "$file")"
      (
        umask 077
        while IFS= read -r name; do
          printf '%s=%q\n' "$name" "''${!name}"
        done < <(export -p | sed -n 's/^declare -x \([A-Za-z_][A-Za-z0-9_]*\)=.*/\1/p' | grep -E "$re" | sort) > "$file.tmp"
        mv "$file.tmp" "$file"
      )
    }
  '';

  # Writes the dev shell's own environment and snapshots of the repo-root env
  # files the dev env reads into $KONDUIT_CONFIGS_DIR. The generated files
  # (wallet keys, CLN TOMLs, faucet keys, per-server env) are written there by
  # the processes that produce them.
  dev-env-configs = writeShellApplication {
    name = "dev-env-configs";
    runtimeInputs = [coreutils];
    text = ''
      set -euo pipefail
      : "''${KONDUIT_CONFIGS_DIR:?}"
      ${write-env-file}
      write_env_file "$KONDUIT_CONFIGS_DIR/dev-shell.env" \
        '^(ROOT_DIR|RUN_DIR|TESTNET_DIR|PROCESS_COMPOSE_YAML|PC_PORT_NUM|CARDONNAY_|CARDANO_|KUPO_|KONDUIT_|CLN_|FAUCET_)'

      # Snapshots of the user-owned inputs, as they were when this run started.
      mkdir -p "$KONDUIT_CONFIGS_DIR/repo"
      for f in .env .env.admin "''${KONDUIT_BLN_ENV_FILE:-}" "''${KONDUIT_BLN_PAYEE_ENV_FILE:-}"; do
        if [ -n "$f" ] && [ -r "$f" ]; then
          install -m 600 "$f" "$KONDUIT_CONFIGS_DIR/repo/$(basename "$f")"
        fi
      done
    '';
  };

  validate-dev-env = writeShellApplication {
    name = "validate-testnet-env";
    runtimeInputs = [coreutils];
    # Check if all variables are defined and if not stop the process.
    text = ''
      set -euo pipefail
      set -x
      : "''${TESTNET_DIR:?}"
      : "''${CARDONNAY_TESTNET_ID:?}"
      : "''${CARDANO_NODE_NETWORK_ID:?}"
      : "''${CARDANO_NODE_SOCKET_PATH:?}"
      : "''${CARDANO_NODE_CONFIG_PATH:?}"
      : "''${KONDUIT_VALIDATOR_HASH:?}"
      : "''${KUPO_INDEXER_DIR:?}"
      : "''${KUPO_INDEXER_PORT:?}"
      : "''${KONDUIT_INDEXER_DB_PATH:?}"
      : "''${KUPO_UTXO_DIR:?}"
      : "''${KUPO_UTXO_PORT:?}"
      : "''${KONDUIT_SERVER_DB_PATH:?}"
      : "''${KONDUIT_SERVER_HOST:?}"
      : "''${KONDUIT_SERVER_PORT:?}"
      : "''${KONDUIT_FX_EVERY:?}"
    '';
  };

  # curl -H 'Accept:application/json' 'http://127.0.0.1:1442/health'

  kupo-readiness-probe = writeShellApplication {
    name = "kupo-readiness-probe";
    runtimeInputs = [coreutils];
    text = ''
      set -x
      : "''${KUPO_PORT:?}"
      STATUS="$(curl -H 'Accept:application/json' "http://127.0.0.1:$KUPO_PORT/health"  | jq -r '.connection_status')"
      if [ "$STATUS" != "connected" ]; then
        echo "Kupo is not ready. Status: $STATUS"
        exit 1
      fi
    '';
  };

  kupo-indexer = writeShellApplication {
    name = "kupo-indexer";
    runtimeInputs = [kupo];
    text = ''
      set -x
      kupo \
        --node-socket "$CARDANO_NODE_SOCKET_PATH" \
        --node-config "$CARDANO_NODE_CONFIG_PATH" \
        --workdir "$KUPO_INDEXER_DIR" \
        --since origin \
        --match "$KONDUIT_VALIDATOR_HASH/*" \
        --log-level Debug
    '';
  };

  kupo-utxo = writeShellApplication {
    name = "kupo-utxo";
    runtimeInputs = [kupo];
    text = ''
      set -x
      kupo \
        --node-socket "$CARDANO_NODE_SOCKET_PATH" \
        --node-config "$CARDANO_NODE_CONFIG_PATH" \
        --prune-utxo \
        --workdir "$KUPO_UTXO_DIR" \
        --port "$KUPO_UTXO_PORT" \
        --match "*/*" \
        --since origin \
        --log-level Error
    '';
  };

  konduit-indexer = writeShellApplication {
    name = "konduit-indexer";
    runtimeInputs = [cardonnay];
    text = ''
      set -x
      export CARGO_TARGET_DIR="''${CARGO_TARGET_DIR:-./.run/cargo-target-indexer}"
      mkdir -p "$CARGO_TARGET_DIR"
      mkdir -p "$(dirname "$KONDUIT_INDEXER_DB_PATH")"
      KONDUIT_INDEXER_KUPO_URL="http://127.0.0.1:$KUPO_INDEXER_PORT" \
        KONDUIT_INDEXER_DB__PATH="$KONDUIT_INDEXER_DB_PATH" \
        cargo run -p konduit-indexer --features=cli -- index
    '';
  };

  cln-demo-configs = writeShellApplication {
    name = "generate-cln-demo-configs";
    runtimeInputs = [coreutils];
    text = ''
      set -euo pipefail
      export CARGO_TARGET_DIR="$RUN_DIR/cargo-target-cln-demo"
      mkdir -p "$CLN_DEMO_CONFIG_DIR"
      # The wallet keys used to live in $RUN_DIR/cln-demo. They are kept once
      # written, so carry existing ones over rather than mint new ones.
      for role in consumer gateway merchant; do
        if [ -f "$RUN_DIR/cln-demo/.env.$role" ]; then
          cp -n "$RUN_DIR/cln-demo/.env.$role" "$CLN_DEMO_CONFIG_DIR/"
        fi
      done
      # The rail config carries no fee: the fee is konduit-server's own
      # (`terms.fee`).
      CLN_GATEWAY_URL="127.0.0.1:$KONDUIT_SERVER_GATEWAY_PORT" \
        CLN_MERCHANT_URL="127.0.0.1:$KONDUIT_SERVER_MERCHANT_PORT" \
        CLN_EXAMPLE_CONFIG_DIR="$CLN_DEMO_CONFIG_DIR" \
        CLN_EXAMPLE_STATE_DIR="$KONDUIT_SERVER_DIR" \
        cargo run -p cln-rail --example consumer_gateway_merchant
      # Wallet keys: owner-only.
      chmod 600 "$CLN_DEMO_CONFIG_DIR"/.env.*
    '';
  };

  # A server's config is three layers (konduit-config): the host address
  # publish-reference-script found, the role's rail config from
  # cln-demo-configs (`[cln]`), and this run's settings, written here. The
  # role's key is the rail's signer and the server's signing key alike, from
  # the same `secrets/<role>.key`.
  mk-konduit-server = {
    role,
    port,
  }:
    writeShellApplication {
      name = "konduit-server-${role}";
      runtimeInputs = [coreutils];
      text = ''
        set -euo pipefail
        export CARGO_TARGET_DIR="$RUN_DIR/cargo-target-server"
        # Output goes to a pipe, which would mean JSON: people read these.
        export LOG_FORMAT="''${LOG_FORMAT:-text}"
        if [ -n "''${KONDUIT_PC_TUI:-}" ]; then
          export FORCE_COLOR=1
        fi
        db="$RUN_DIR/konduit-server-${role}/konduit-server.db"
        mkdir -p "$(dirname "$db")"
        config="$KONDUIT_CONFIGS_DIR/konduit-server-${role}.toml"
        cat > "$config" <<TOML
        signing_key_file = "$CLN_DEMO_CONFIG_DIR/secrets/${role}.key"
        listen = "127.0.0.1:${toString port}"

        [terms]
        close_period = "30s"
        fee = 1441

        [admin]
        every = "2s"
        min_single = 1
        min_total = 1

        [db]
        path = "$db"

        [cardano]
        backend = "kupo-node"
        socket = "$CARDANO_NODE_SOCKET_PATH"
        network_magic = $CARDANO_NODE_NETWORK_ID
        kupo_uri = "http://127.0.0.1:$KUPO_UTXO_PORT"

        [fx]
        source = "fixed"
        bitcoin = 60000
        ada = 0.5
        TOML

        # Gateway only: BLN from the user's env file, in its own names, mapped
        # onto the server's. Env, so the secrets stay out of the TOML above.
        # shellcheck disable=SC2050
        if [ "${role}" = gateway ] && [ -n "''${KONDUIT_BLN_ENV_FILE:-}" ] && [ -f "$KONDUIT_BLN_ENV_FILE" ]; then
          set -a
          # shellcheck disable=SC1090
          source "$KONDUIT_BLN_ENV_FILE"
          set +a
          case "''${KONDUIT_BLN_BACKEND:-}" in
            lnd)
              export KONDUIT_SERVER_BLN__MACAROON="''${KONDUIT_BLN_MACAROON:?KONDUIT_BLN_MACAROON is required for LND}"
              if [ -n "''${KONDUIT_BLN_TLS:-}" ]; then
                export KONDUIT_SERVER_BLN__TLS_CERTIFICATE_FILE="$KONDUIT_BLN_TLS"
              fi
              ;;
            cln)
              export KONDUIT_SERVER_BLN__RUNE="''${KONDUIT_BLN_RUNE:?KONDUIT_BLN_RUNE is required for CLN}"
              ;;
            *) echo "KONDUIT_BLN_BACKEND must be lnd or cln when BLN is configured" >&2; exit 1 ;;
          esac
          export KONDUIT_SERVER_BLN__BACKEND="$KONDUIT_BLN_BACKEND"
          export KONDUIT_SERVER_BLN__URL="''${KONDUIT_BLN_URL:?KONDUIT_BLN_URL is required}"
          if [ -n "''${KONDUIT_BLN_BLOCK_TIME:-}" ]; then
            export KONDUIT_SERVER_BLN__BLOCK_TIME="$KONDUIT_BLN_BLOCK_TIME"
          fi
        fi

        cargo run -p konduit-server -- \
          --config "$KONDUIT_CONFIGS_DIR/konduit-host.toml" \
          --config "$CLN_DEMO_CONFIG_DIR/${role}.toml" \
          --config "$config" \
          serve
      '';
    };

  konduit-server-gateway = mk-konduit-server {
    role = "gateway";
    port = 5663;
  };

  konduit-server-merchant = mk-konduit-server {
    role = "merchant";
    port = 5664;
  };

  konduit-server-readiness-probe = writeShellApplication {
    name = "konduit-server-readiness-probe";
    runtimeInputs = [curl];
    text = ''
      set -euo pipefail
      : "''${KONDUIT_SERVER_PORT:?}"
      curl --fail --silent --show-error \
        "http://127.0.0.1:$KONDUIT_SERVER_PORT/health" > /dev/null
    '';
  };

  validate-bln-config = writeShellApplication {
    name = "validate-bln-config";
    runtimeInputs = [coreutils];
    text = ''
      set -euo pipefail
      file="''${KONDUIT_BLN_ENV_FILE:-}"
      if [ -z "$file" ] || [ ! -e "$file" ]; then
        echo "BLN disabled (no readable BLN runtime env file configured)"
        exit 0
      fi
      [ -r "$file" ] || { echo "BLN env file is not readable: $file" >&2; exit 1; }
      set -a
      # shellcheck disable=SC1090
      source "$file"
      set +a
      if [ -z "''${KONDUIT_BLN_BACKEND:-}" ]; then
        echo "BLN disabled (KONDUIT_BLN_BACKEND is unset)"
        exit 0
      fi
      case "$KONDUIT_BLN_BACKEND" in
        lnd) : "''${KONDUIT_BLN_URL:?KONDUIT_BLN_URL required}"; : "''${KONDUIT_BLN_MACAROON:?KONDUIT_BLN_MACAROON required}" ;;
        cln) : "''${KONDUIT_BLN_URL:?KONDUIT_BLN_URL required}"; : "''${KONDUIT_BLN_RUNE:?KONDUIT_BLN_RUNE required}" ;;
        *) echo "KONDUIT_BLN_BACKEND must be lnd or cln" >&2; exit 1 ;;
      esac
      echo "BLN configuration valid for $KONDUIT_BLN_BACKEND (credentials hidden)"
    '';
  };

  # Publishes the konduit reference script to the local testnet.
  #
  # The server refuses to start without it: the admin service looks the script
  # up at KONDUIT_HOST_ADDRESS and errors out when it is not there. The testnet
  # is recreated on every `process-compose up` (clear-testnet-state wipes
  # $TESTNET_DIR), so the script has to be published again every time.
  publish-reference-script = writeShellApplication {
    name = "publish-reference-script";
    runtimeInputs = [cardano-cli jq];
    text = ''
      set -euo pipefail
      set -x

      : "''${CARDANO_NODE_SOCKET_PATH:?}"
      : "''${CARDANO_NODE_NETWORK_ID:?}"
      : "''${FAUCET_ADDR_FILE:?}"
      : "''${FAUCET_SKEY_FILE:?}"

      export CARGO_TARGET_DIR="''${CARGO_TARGET_DIR:-./.run/cargo-target-cli}"
      mkdir -p "$CARGO_TARGET_DIR"

      # The konduit cli reads the .env files of the repo itself, but the cardano
      # connection has to point at the testnet of this run, not at whatever the
      # .env files happen to carry.
      export KONDUIT_CARDANO_BACKEND="kupo-node"
      export KONDUIT_NODE_SOCKET="$CARDANO_NODE_SOCKET_PATH"
      export KONDUIT_NETWORK="$CARDANO_NODE_NETWORK_ID"
      export KONDUIT_KUPO_URI="http://127.0.0.1:$KUPO_UTXO_PORT"

      # 200 ada for the admin wallet. The deployment pays the fee and the
      # reference script output has to carry its min ada, so a few tens of
      # ada are needed at least.
      ADMIN_FUNDS="200000000"
      # Below this the admin wallet cannot pay for the deployment.
      ADMIN_MIN_LOVELACE="50000000"

      konduit_cli() {
        cargo run -q -p konduit-cli -- "$@"
      }

      # The addresses, as the cli resolves them. The cli reads the .env files
      # of the repo itself, so these are the addresses the server uses as
      # well: the admin wallet pays for the deployment, the host address is
      # where the reference script ends up.
      admin_config="$(konduit_cli admin show config)"
      admin_address="$(sed -n 's/^address = //p' <<< "$admin_config")"
      host_address="$(sed -n 's/^host_address = //p' <<< "$admin_config")"
      : "''${admin_address:?publish-reference-script needs the admin address}"
      : "''${host_address:?publish-reference-script needs the host address}"
      # The servers' config layer naming it, so they look where the script went.
      mkdir -p "$KONDUIT_CONFIGS_DIR"
      printf 'host_address = "%s"\n' "$host_address" > "$KONDUIT_CONFIGS_DIR/konduit-host.toml"

      # The reference script is published at the host address. The server
      # looks for it there, so its presence is what this process is about.
      script_published() {
        cardano-cli query utxo --address "$host_address" \
          --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
          --socket-path "$CARDANO_NODE_SOCKET_PATH" \
          --output-json \
          | jq -e 'to_entries | map(select(.value.referenceScript != null)) | length > 0' > /dev/null
      }

      if script_published; then
        echo "the reference script is already published at $host_address"
        exit 0
      fi

      # The lovelace the admin wallet holds.
      admin_balance() {
        cardano-cli query utxo --address "$admin_address" \
          --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
          --socket-path "$CARDANO_NODE_SOCKET_PATH" \
          --output-json \
          | jq '[.[] | .value.lovelace] | add // 0'
      }

      if [ "$(admin_balance)" -lt "$ADMIN_MIN_LOVELACE" ]; then
        faucet_address="$(cat "$FAUCET_ADDR_FILE")"
        faucet_utxo="$(cardano-cli query utxo --address "$faucet_address" \
          --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
          --socket-path "$CARDANO_NODE_SOCKET_PATH" \
          --output-json | jq -r 'keys[0] // empty')"
        if [ -z "$faucet_utxo" ]; then
          echo "the faucet $faucet_address has no utxo to fund $admin_address with" >&2
          exit 1
        fi

        tx_body="$(mktemp)"
        tx_signed="$(mktemp)"
        cardano-cli conway transaction build \
          --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
          --socket-path "$CARDANO_NODE_SOCKET_PATH" \
          --tx-in "$faucet_utxo" \
          --tx-out "$admin_address+$ADMIN_FUNDS" \
          --change-address "$faucet_address" \
          --out-file "$tx_body"
        cardano-cli conway transaction sign \
          --tx-body-file "$tx_body" \
          --signing-key-file "$FAUCET_SKEY_FILE" \
          --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
          --out-file "$tx_signed"
        cardano-cli conway transaction submit \
          --testnet-magic "$CARDANO_NODE_NETWORK_ID" \
          --socket-path "$CARDANO_NODE_SOCKET_PATH" \
          --tx-file "$tx_signed"

        # The deployment spends the funding, so wait for it to confirm.
        for _ in $(seq 60); do
          if [ "$(admin_balance)" -ge "$ADMIN_MIN_LOVELACE" ]; then
            break
          fi
          sleep 2
        done
        if [ "$(admin_balance)" -lt "$ADMIN_MIN_LOVELACE" ]; then
          echo "the funding of $admin_address did not confirm" >&2
          exit 1
        fi
      fi

      # Publish the reference script at the host address.
      konduit_cli admin tx deploy

      # Wait for the script to show up, the server looks for it there.
      for _ in $(seq 60); do
        if script_published; then
          konduit_cli admin show tip
          exit 0
        fi
        sleep 2
      done

      echo "the reference script did not show up at $host_address" >&2
      exit 1
    '';
  };
in
  (formats.yaml {}).generate "process-compose.yaml" {
    version = "0.5";
    log_location = ".pc.log";
    processes =
      testnet-processes
      // {
        validate-dev-env = {
          command = "${validate-dev-env}/bin/validate-testnet-env";
          log_location = "./.run/validate-dev-env.log";
          namespace = "indexers";
        };

        kupo-indexer = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "initialize-testnet".condition = "process_healthy";
          };
          command = "${kupo-indexer}/bin/kupo-indexer";
          log_location = "./.run/kupo-indexer.log";
          namespace = "indexers";
          readiness_probe = {
            exec = {
              command = "KUPO_PORT=$KUPO_INDEXER_PORT ${kupo-readiness-probe}/bin/kupo-readiness-probe";
            };
            initial_delay_seconds = 10; # after we reduced the internal sleep
            period_seconds = 2;
            timeout_seconds = 5;
            success_threshold = 1;
            failure_threshold = 300;
          };
        };

        kupo-utxo = {
          command = "${kupo-utxo}/bin/kupo-utxo";
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "initialize-testnet".condition = "process_healthy";
          };
          log_location = "./.run/kupo-utxo.log";
          namespace = "indexers";
          readiness_probe = {
            exec = {
              command = "KUPO_PORT=$KUPO_UTXO_PORT ${kupo-readiness-probe}/bin/kupo-readiness-probe";
            };
            initial_delay_seconds = 10; # after we reduced the internal sleep
            period_seconds = 2;
            timeout_seconds = 5;
            success_threshold = 1;
            failure_threshold = 300;
          };
        };

        konduit-indexer = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "kupo-indexer".condition = "process_healthy";
          };
          command = "${konduit-indexer}/bin/konduit-indexer";
          log_location = "./.run/konduit-indexer.log";
          namespace = "indexers";
          schedule = {
            interval = "10s";
            run_on_start = true;
            max_concurrent = 1;
          };
        };

        # Genesis can only carry the original 251 PlutusV3 cost parameters, so
        # the full model is voted in after start (~7 min). Scripts using newer
        # builtins (Aiken's Value builtins, e.g. unValueData) fail with an
        # OutOfExError until this completes. The servers wait for it: their
        # claimer reads the cost model once, at start.
        enact-plutusv3-cost-model = {
          depends_on."initialize-testnet".condition = "process_healthy";
          command = "bash \"$ROOT_DIR/flake/heavy/scripts/enact-plutusv3-cost-model.sh\"";
          log_location = "./.run/enact-plutusv3-cost-model.log";
          namespace = "testnet";
        };

        dev-env-configs = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "initialize-testnet".condition = "process_healthy";
          };
          command = "${dev-env-configs}/bin/dev-env-configs";
          log_location = "./.run/dev-env-configs.log";
          namespace = "server";
        };

        cln-demo-configs = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
          };
          command = "${cln-demo-configs}/bin/generate-cln-demo-configs";
          log_location = "./.run/cln-demo-configs.log";
          namespace = "server";
        };

        validate-bln-config = {
          depends_on."validate-dev-env".condition = "process_completed_successfully";
          command = "${validate-bln-config}/bin/validate-bln-config";
          log_location = "./.run/validate-bln-config.log";
          namespace = "server";
        };

        publish-reference-script = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "initialize-testnet".condition = "process_healthy";
            "kupo-utxo".condition = "process_healthy";
            "set-faucet-info".condition = "process_completed_successfully";
          };
          command = "${publish-reference-script}/bin/publish-reference-script";
          log_location = "./.run/publish-reference-script.log";
          namespace = "server";
        };

        # Funds the demo wallets that hold too little. Re-fire with
        # `process-compose process start fund-demo-wallets`. After
        # publish-reference-script, which spends from the faucet too.
        fund-demo-wallets = {
          depends_on = {
            "set-faucet-info".condition = "process_completed_successfully";
            "cln-demo-configs".condition = "process_completed_successfully";
            "publish-reference-script".condition = "process_completed_successfully";
          };
          command = "bash \"$ROOT_DIR/flake/heavy/scripts/fund-demo-wallets.sh\"";
          log_location = "./.run/fund-demo-wallets.log";
          namespace = "server";
        };

        konduit-server-merchant = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "initialize-testnet".condition = "process_healthy";
            "publish-reference-script".condition = "process_completed_successfully";
            # The claimer reads the protocol parameters once, at start.
            "enact-plutusv3-cost-model".condition = "process_completed_successfully";
            "kupo-utxo".condition = "process_healthy";
            "cln-demo-configs".condition = "process_completed_successfully";
          };
          command = "${konduit-server-merchant}/bin/konduit-server-merchant";
          log_location = "./.run/konduit-server-merchant.log";
          namespace = "server";
          readiness_probe = {
            exec.command = "KONDUIT_SERVER_PORT=$KONDUIT_SERVER_MERCHANT_PORT ${konduit-server-readiness-probe}/bin/konduit-server-readiness-probe";
            initial_delay_seconds = 1;
            period_seconds = 2;
            timeout_seconds = 5;
            success_threshold = 1;
            failure_threshold = 60;
          };
        };

        # On demand: `process-compose process start smoke-dual-rail`.
        smoke-dual-rail = {
          disabled = true;
          depends_on = {
            "konduit-server-gateway".condition = "process_healthy";
            "konduit-server-merchant".condition = "process_healthy";
            "fund-demo-wallets".condition = "process_completed_successfully";
          };
          command = "bash \"$ROOT_DIR/flake/heavy/scripts/smoke-dual-rail.sh\"";
          log_location = "./.run/smoke-dual-rail.log";
          namespace = "server";
        };

        konduit-server-gateway = {
          depends_on = {
            "validate-dev-env".condition = "process_completed_successfully";
            "validate-bln-config".condition = "process_completed_successfully";
            "initialize-testnet".condition = "process_healthy";
            "publish-reference-script".condition = "process_completed_successfully";
            # The claimer reads the protocol parameters once, at start.
            "enact-plutusv3-cost-model".condition = "process_completed_successfully";
            "kupo-utxo".condition = "process_healthy";
            "cln-demo-configs".condition = "process_completed_successfully";
            "konduit-server-merchant".condition = "process_healthy";
          };
          command = "${konduit-server-gateway}/bin/konduit-server-gateway";
          log_location = "./.run/konduit-server-gateway.log";
          namespace = "server";
          readiness_probe = {
            exec.command = "KONDUIT_SERVER_PORT=$KONDUIT_SERVER_GATEWAY_PORT ${konduit-server-readiness-probe}/bin/konduit-server-readiness-probe";
            initial_delay_seconds = 1;
            period_seconds = 2;
            timeout_seconds = 5;
            success_threshold = 1;
            failure_threshold = 60;
          };
        };
      };
  }
