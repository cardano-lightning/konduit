"""Wire the two CLN test nodes into the light stack without exporting their runes."""

import json
import os
import re
import sys
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import uuid

OUTBOUND = "cln-test (colo1)"
PAYEE = "cln-test (colo2)"
TEST_CHAINS = {"testnet", "testnet3", "testnet4", "signet", "regtest"}


class FixtureError(Exception):
    pass


def node(config, name):
    matches = [entry for entry in config["servers"] if entry.get("name") == name]
    if len(matches) != 1:
        raise FixtureError(f"expected exactly one entry for {name}")
    entry = matches[0]
    if entry["wallet_interface"] != "Core Lightning (CLNRest)":
        raise FixtureError(f"{name} must use CLNRest")
    address = urllib.parse.urlsplit(entry["server_address"])
    port = int(entry["rest_port"])
    rune = entry["rune"]
    if (
        address.scheme != "https"
        or not address.hostname
        or address.username is not None
        or address.port not in (None, port)
        or address.path not in ("", "/")
        or address.query
        or address.fragment
        or not 0 < port < 65536
        or not re.fullmatch(r"[A-Za-z0-9_\-=]+", rune)
    ):
        raise FixtureError(f"invalid HTTPS address, port or rune for {name}")
    host = address.hostname
    if ":" in host:
        host = f"[{host}]"
    return f"https://{host}:{port}", rune


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None  # Never forward a Rune header to a redirect target.


def rpc(config, name, method, params):
    url, rune = node(config, name)
    opener = urllib.request.build_opener(NoRedirect())
    request = urllib.request.Request(
        f"{url}/v1/{method}",
        data=json.dumps(params).encode(),
        headers={"Rune": rune, "Content-Type": "application/json"},
    )
    try:
        with opener.open(request, timeout=5) as response:
            return json.load(response)
    except urllib.error.HTTPError as exc:
        # Do not surface response bodies or credential-bearing requests.
        raise FixtureError(f"{name}: {method} returned HTTP {exc.code}") from None
    except (OSError, ValueError):
        raise FixtureError(f"{name}: {method} failed") from None


def serve(config, command):
    url, rune = node(config, OUTBOUND)
    # The gateway gets only its own rune, in an anonymous Linux file. No
    # credential is put into process-compose, argv, the environment or .run.
    with os.fdopen(os.memfd_create("konduit-bln"), "w", encoding="utf-8") as layer:
        layer.write(f'[bln]\nbackend = "cln"\nurl = {json.dumps(url)}\nrune = {json.dumps(rune)}\n')
        layer.flush()
        fd = layer.fileno()
        os.set_inheritable(fd, True)
        env = {
            key: value for key, value in os.environ.items()
            if not key.startswith("KONDUIT_SERVER_BLN__")
        }
        os.execve(
            command[0], [*command, "--config", f"/proc/self/fd/{fd}", "serve"], env
        )


def invoice(config, amount):
    if amount <= 0:
        raise FixtureError("invoice amount must be positive")
    sender = rpc(config, OUTBOUND, "getinfo", {})
    receiver = rpc(config, PAYEE, "getinfo", {})
    if sender["network"] not in TEST_CHAINS or sender["network"] != receiver["network"]:
        raise FixtureError("both CLN nodes must be on the same test network")
    if not sender["id"] or not receiver["id"] or sender["id"] == receiver["id"]:
        raise FixtureError("the gateway and payee must be different CLN nodes")
    label = f"konduit-light-{uuid.uuid4().hex}"
    result = rpc(config, PAYEE, "invoice", {
        "amount_msat": f"{amount}msat",
        "label": label,
        "description": "Konduit light smoke",
    })
    print(json.dumps({"label": label, "bolt11": result["bolt11"]}))


def settled(config, label, amount, secret):
    if not re.fullmatch(r"[0-9a-f]{64}", secret):
        raise FixtureError("expected a 32-byte payment preimage")
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        result = rpc(config, PAYEE, "listinvoices", {"label": label})
        for item in result["invoices"]:
            if item["label"] == label and item["status"] == "paid":
                received = int(str(item["amount_received_msat"]).removesuffix("msat"))
                if item["payment_preimage"] != secret or received < amount:
                    raise FixtureError("payee reported a different preimage or insufficient amount")
                return
        time.sleep(2)
    raise FixtureError("payee did not confirm settlement")


def main():
    path, action, *args = sys.argv[1:]
    with open(path, "rb") as file:
        config = tomllib.load(file)
    if action == "serve" and args:
        serve(config, args)
    elif action == "invoice" and len(args) == 1:
        invoice(config, int(args[0]))
    elif action == "settled" and len(args) == 2:
        settled(config, args[0], int(args[1]), sys.stdin.readline().strip())
    else:
        raise FixtureError("expected serve, invoice or settled")


if __name__ == "__main__":
    try:
        main()
    except FixtureError as err:
        sys.exit(f"BLN fixture: {err}")
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        sys.exit("BLN fixture: could not read the configuration or process the CLN response")
