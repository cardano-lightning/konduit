import copy
import hashlib
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import patch

import resources


class MerchantTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.args = [str(Path(directory.name) / "claims.sqlite3"), "http://127.0.0.1:5675",
                     "", "", "1000", "100000", ""]
        self.host = resources.Merchant(self.args)
        expires = resources.now_ms() + 60_000
        self.preimages = [b"a" * 32, b"b" * 32]
        self.locks = [hashlib.sha256(secret).hexdigest() for secret in self.preimages]
        native = {"lock": self.locks[0], "payee": "01" * 32}, expires
        bln = "test fixture invoice", {
            "lock": self.locks[1], "payee": "02" + "ab" * 32, "network": "signet",
            "expires_at_ms": expires, "expiry_seconds": 60,
        }
        with patch.object(self.host, "native_invoice", return_value=native), \
                patch.object(self.host, "lightning_invoice", return_value=bln):
            self.offers = self.host.issue()["accepts"]

    def proof(self, index):
        return {"x402Version": 2, "accepted": copy.deepcopy(self.offers[index]),
                "payload": {"preimage": self.preimages[index].hex()}}

    def test_both_rails_are_alternatives(self):
        self.assertEqual([offer["amount"] for offer in self.offers], ["1000", "100000"])
        self.assertEqual(self.offers[0]["extra"]["purchaseId"], self.offers[1]["extra"]["purchaseId"])
        status, receipt, body = self.host.settle(self.proof(1))
        self.assertEqual((status, receipt["transaction"]), (200, self.locks[1]))
        self.assertEqual(body["purchaseId"], self.offers[1]["extra"]["purchaseId"])
        restarted = resources.Merchant(self.args)
        for index in (0, 1):
            status, receipt, body = restarted.settle(self.proof(index))
            self.assertEqual((status, receipt["errorReason"], body), (402, "duplicate_settlement", None))

    def test_wrong_preimage_and_tampered_amount_do_not_claim(self):
        wrong = self.proof(0)
        wrong["payload"]["preimage"] = self.preimages[1].hex()
        changed = self.proof(0)
        changed["accepted"]["amount"] = "1"
        for proof in (wrong, changed):
            self.assertEqual(self.host.settle(proof)[0], 402)
        self.assertEqual(self.host.settle(self.proof(0))[0], 200)

    def test_concurrent_redemption(self):
        with ThreadPoolExecutor(2) as threads:
            results = list(threads.map(self.host.settle, [self.proof(0), self.proof(1)]))
        self.assertEqual(sorted(status for status, _, _ in results), [200, 402])

    def test_expired_invoice_does_not_claim(self):
        with patch.object(resources, "now_ms", return_value=resources.now_ms() + 120_000):
            status, receipt, _ = self.host.settle(self.proof(0))
        self.assertEqual((status, receipt["errorReason"]), (402, "invoice_expired"))


if __name__ == "__main__":
    unittest.main()
