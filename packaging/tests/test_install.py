"""Install roles share the same listener rules and never accept a server URL with credentials."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import server
import agent


class InstallTests(unittest.TestCase):
    def test_join_ticket_uses_the_installed_service_account_for_its_authority(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        with patch.object(server.pwd, "getpwnam", return_value=SimpleNamespace(pw_uid=234)) as account:
            self.assertEqual(server.database_env()["INFR_SERVER_UID"], "234")
            account.assert_called_once_with("infrensic")

    def test_gateway_name_and_local_endpoint(self):
        self.assertEqual(server.listener("10.77.0.71:7443", "orchard.local", "gateway"),
                         ("10.77.0.71", 7443))
        self.assertEqual(agent.url("[fd00::2]", 7443), "https://[fd00::2]:7443")

    def test_reserved_and_wildcard_for_both_roles(self):
        for role in ("gateway", "otlp"):
            for address in ("0.0.0.0:7440", "[::]:7440", "127.0.0.1:8787", "127.0.0.1:7480"):
                with self.subTest(role=role, address=address), self.assertRaises(ValueError):
                    server.listener(address, "localhost", role)

    def test_agent_accepts_only_an_origin(self):
        for address in ("http://orchard:7443", "https://private@orchard:7443",
                        "https://orchard:7443/path", "https://orchard:7443?secret",
                        "https://orchard:8787", "https://orchard:7443\nEnvironment=X"):
            with self.subTest(), self.assertRaises(ValueError):
                agent.gateway(address)


if __name__ == "__main__":
    unittest.main()
