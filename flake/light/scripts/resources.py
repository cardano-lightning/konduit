"""Loopback-only merchant resource for the private x402 dual-rail smoke."""

import base64
import hashlib
import hmac
import json
import re
import sqlite3
import subprocess
import sys
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import Request, ProxyHandler, build_opener


# Reuse the team test-node credential handling without loading payer credentials
# into a subprocess or passing either rune on the command line.
import importlib

fixture = importlib.import_module("bln-fixture")
PATH = "/resource"


def now_ms():
    return time.time_ns() // 1_000_000


def encoded(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def open_db(path):
    return sqlite3.connect(path, timeout=5)


class Merchant:
    def __init__(self, args):
        self.db, self.origin, self.merchant, bin_dir, cln, bln, self.config = args
        self.bln_cli = str(Path(bin_dir) / "bln-cli")
        self.cln_price, self.bln_price = int(cln), int(bln)
        if min(self.cln_price, self.bln_price) <= 0:
            raise ValueError("prices must be positive")
        if self.config:
            with open(self.config, "rb") as stream:
                self.config = fixture.tomllib.load(stream)
        with open_db(self.db) as db:
            db.execute("""
                CREATE TABLE IF NOT EXISTS purchases(
                    id TEXT PRIMARY KEY, url TEXT NOT NULL, claimed TEXT,
                    expires INTEGER NOT NULL
                )
            """)
            db.execute("""
                CREATE TABLE IF NOT EXISTS offers(
                    purchase TEXT NOT NULL, method TEXT NOT NULL,
                    terms TEXT NOT NULL, lock TEXT NOT NULL UNIQUE, expires INTEGER NOT NULL,
                    PRIMARY KEY (purchase, method)
                )
            """)

    def bln(self, *args):
        result = subprocess.run(
            [self.bln_cli, *args], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            check=True, timeout=8,
        )
        return json.loads(result.stdout)

    def native_invoice(self):
        request = Request(
            self.merchant + "/pay/konduit/invoice",
            json.dumps({"amount": self.cln_price}).encode(),
            {"Content-Type": "application/json", "Accept": "application/json"},
        )
        opener = build_opener(ProxyHandler({}), fixture.NoRedirect())
        with opener.open(request, timeout=5) as response:
            native = json.load(response)
        timeout = native["timeout"]
        expires = timeout["secs"] * 1000 + timeout["nanos"] // 1_000_000
        if (native["amount"] != self.cln_price or expires <= now_ms()
                or not re.fullmatch(r"[a-f0-9]{64}", native["lock"])
                or not re.fullmatch(r"[a-f0-9]{64}", native["payee"])):
            raise ValueError("invalid native invoice")
        return native, expires

    def lightning_invoice(self, purchase):
        if self.config:
            bolt11 = fixture.rpc(self.config, fixture.PAYEE, "invoice", {
                "amount_msat": f"{self.bln_price}msat",
                "label": f"konduit-x402-{purchase}",
                "description": "Konduit light x402 smoke",
                "expiry": 300,
            })["bolt11"]
        else:
            bolt11 = self.bln(
                "invoice", "--amount-msat", str(self.bln_price),
                "--description", "Konduit light x402 smoke",
            )["bolt11"]
        facts = self.bln("inspect-test-invoice", bolt11)
        if facts["amount_msat"] != self.bln_price or facts["expires_at_ms"] <= now_ms():
            raise ValueError("invalid Lightning invoice")
        return bolt11, facts

    def issue(self):
        purchase = uuid.uuid4().hex
        native, native_expiry = self.native_invoice()
        bolt11, facts = self.lightning_invoice(purchase)
        url = self.origin + PATH

        def offer(method, network, asset, amount, payee, lifetime, invoice):
            return {
                "scheme": "exact", "network": network, "asset": asset, "amount": str(amount),
                "payTo": payee, "maxTimeoutSeconds": lifetime,
                "extra": {
                    "assetTransferMethod": method, "paymentFlow": "upfront",
                    "purchaseId": purchase, "invoice": invoice,
                },
            }

        native_offer = offer(
            "konduit-cln-v1", "cardano:devnet-42", "lovelace", self.cln_price, native["payee"],
            max(1, (native_expiry - now_ms() + 999) // 1000),
            {"lock": native["lock"], "expiresAtMs": native_expiry},
        )
        lightning_offer = offer(
            "konduit-bln-v1", "konduit-ln:" + facts["network"], "BTC", self.bln_price,
            facts["payee"], facts["expiry_seconds"], bolt11,
        )
        with open_db(self.db) as db:
            expired = "SELECT id FROM purchases WHERE expires <= ?"
            db.execute(f"DELETE FROM offers WHERE purchase IN ({expired})", (now_ms(),))
            db.execute("DELETE FROM purchases WHERE expires <= ?", (now_ms(),))
            db.execute("INSERT INTO purchases VALUES (?, ?, NULL, ?)",
                       (purchase, url, max(native_expiry, facts["expires_at_ms"])))
            db.executemany("INSERT INTO offers VALUES (?, ?, ?, ?, ?)", [
                (purchase, "konduit-cln-v1", encoded(native_offer), native["lock"], native_expiry),
                (purchase, "konduit-bln-v1", encoded(lightning_offer), facts["lock"], facts["expires_at_ms"]),
            ])
        return {"x402Version": 2, "resource": {"url": url}, "accepts": [native_offer, lightning_offer]}

    def settle(self, proof):
        accepted = proof["accepted"]
        extra = accepted["extra"]
        method, purchase = extra["assetTransferMethod"], extra["purchaseId"]
        preimage = proof["payload"]["preimage"]
        if (proof["x402Version"] != 2 or not re.fullmatch(r"[a-f0-9]{64}", preimage)
                or not re.fullmatch(r"[a-f0-9]{32}", purchase)):
            raise ValueError("invalid payment")
        digest = hashlib.sha256(bytes.fromhex(preimage)).hexdigest()
        with open_db(self.db) as db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute("""
                SELECT terms, lock, offers.expires, url, claimed
                FROM offers JOIN purchases ON purchases.id = offers.purchase
                WHERE purchase = ? AND method = ?
            """, (purchase, method)).fetchone()
            if (row is None or row[0] != encoded(accepted) or row[3] != self.origin + PATH
                    or not hmac.compare_digest(row[1], digest)):
                return 402, self.rejected("invalid_payment"), None
            if row[4] is not None:
                return 402, self.rejected("duplicate_settlement", accepted["network"]), None
            if row[2] <= now_ms():
                return 402, self.rejected("invoice_expired", accepted["network"]), None
            db.execute("UPDATE purchases SET claimed = ? WHERE id = ?", (method, purchase))
        return 200, {"success": True, "transaction": digest, "network": accepted["network"]}, {
            "resource": "hello from the Konduit merchant", "purchaseId": purchase,
        }

    @staticmethod
    def rejected(reason, network=""):
        return {"success": False, "errorReason": reason, "transaction": "", "network": network}

    def verify(self, transactions):
        """Post-smoke accounting, not part of resource authorization."""
        if len(transactions) != 4 or len(set(transactions)) != 4:
            raise ValueError("expected four distinct payment hashes")
        for lock, method in zip(transactions, ["cln", "bln", "cln", "bln"]):
            with open_db(self.db) as db:
                row = db.execute("""
                    SELECT terms FROM offers JOIN purchases ON purchases.id = offers.purchase
                    WHERE lock = ? AND purchases.claimed = offers.method AND offers.method = ?
                """, (lock, f"konduit-{method}-v1")).fetchone()
            if row is None:
                raise ValueError("missing claimed purchase")
            if method == "bln":
                amount = int(json.loads(row[0])["amount"])
                if self.config:
                    (status,) = fixture.rpc(self.config, fixture.PAYEE, "listinvoices",
                                           {"payment_hash": lock})["invoices"]
                    paid = status["status"] == "paid"
                    received = int(str(status["amount_received_msat"]).removesuffix("msat"))
                else:
                    status = self.bln("invoice-status", "--payment-hash", lock)
                    paid = status["state"] == "paid"
                    received = status["amount_received_msat"]
                if not paid or received < amount:
                    raise ValueError("Lightning receiver did not confirm payment")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        # No request or payment headers in process-compose logs.
        pass

    def reply(self, status, body, name=None, value=None):
        data = encoded(body).encode()
        self.send_response(status)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if name:
            self.send_header(name, base64.b64encode(encoded(value).encode()).decode())
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/health":
            self.reply(200, {"ready": True})
        elif (self.path != PATH or self.headers.get("Transfer-Encoding") is not None
              or self.headers.get("Content-Length", "0") != "0"):
            self.reply(404, {})
        else:
            proofs = self.headers.get_all("Payment-Signature", [])
            try:
                if not proofs:
                    self.reply(402, {}, "PAYMENT-REQUIRED", self.server.merchant.issue())
                    return
                if len(proofs) != 1 or len(proofs[0]) > 8192:
                    raise ValueError("invalid payment header")
                proof = json.loads(base64.b64decode(proofs[0], validate=True))
                status, receipt, body = self.server.merchant.settle(proof)
                self.reply(status, body, "PAYMENT-RESPONSE", receipt)
            except (ValueError, TypeError, KeyError):
                if proofs:
                    self.reply(400, {}, "PAYMENT-RESPONSE", Merchant.rejected("invalid_payment"))
                else:
                    self.reply(503, {"error": "invoice issuance failed"})
            except (OSError, subprocess.SubprocessError, sqlite3.Error, fixture.FixtureError):
                self.reply(503, {"error": "merchant unavailable"})


def main():
    action, *args = sys.argv[1:]
    app = Merchant(args[:7])
    if action == "serve":
        port = int(app.origin.rsplit(":", 1)[1])
        with ThreadingHTTPServer(("127.0.0.1", port), Handler) as server:
            server.merchant = app
            server.serve_forever()
    elif action == "verify":
        app.verify(args[7:])
    else:
        raise ValueError("expected serve or verify")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TypeError, KeyError, OSError, subprocess.SubprocessError, sqlite3.Error,
            fixture.FixtureError):
        sys.exit("merchant resources: operation failed (check receiver configuration and test funds)")
