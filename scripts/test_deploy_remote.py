"""scripts/deploy_remote.pyのテスト。`python3 -m unittest discover -s scripts`で動かす。

外のコマンド（cargo・ssh・scp）は動かさず、偽の`run`で受け答えを決めて手順を確かめる。
"""

import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import deploy_remote as dr  # noqa: E402

DIGEST = "ab" * 32


class FakeRemote:
    """sshとscpの偽物。先の版・届いた中身のハッシュ・失敗させる手順を決められる。"""

    def __init__(self, before="0.10.0", after="0.13.0", digest=DIGEST, fail=()):
        self.version = before
        self.after = after
        self.digest = digest
        self.fail = set(fail)
        self.calls = []

    def run(self, argv):
        self.calls.append(argv)
        if argv[0] == "scp":
            return (1, "") if "scp" in self.fail else (0, "")
        command = argv[-1]
        if command.endswith("--version"):
            return (0, f"folio {self.version}\n") if self.version else (127, "")
        if command.startswith("sha256sum"):
            return 0, f"{self.digest}  /home/u/.local/bin/folio.new\n"
        if command.startswith("chmod"):
            if "mv" in self.fail:
                return 1, ""
            self.version = self.after
            return 0, ""
        return 0, ""

    def commands(self):
        return [c[-1] for c in self.calls if c[0] == "ssh"]


class ResolveHost(unittest.TestCase):
    def test_order_is_arg_env_file(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as f:
            f.write("# 送り先\n\nfromfile\n")
        try:
            self.assertEqual(dr.resolve_host("a", {"FOLIO_REMOTE": "b"}, f.name), "a")
            self.assertEqual(dr.resolve_host(None, {"FOLIO_REMOTE": "b"}, f.name), "b")
            self.assertEqual(dr.resolve_host(None, {}, f.name), "fromfile")
        finally:
            os.unlink(f.name)

    def test_missing_host_says_how_to_set_it(self):
        with self.assertRaises(dr.Failed) as e:
            dr.resolve_host(None, {}, "/nonexistent/.deploy-remote")
        self.assertIn("--host", str(e.exception))


class Helpers(unittest.TestCase):
    def test_parse_version(self):
        self.assertEqual(dr.parse_version("folio 0.13.0\n"), "0.13.0")
        self.assertIsNone(dr.parse_version("bash: folio: not found"))
        self.assertIsNone(dr.parse_version(""))

    def test_remote_path_keeps_tilde(self):
        self.assertEqual(dr.remote_path_expr("~/.local/bin/folio"), "~/.local/bin/folio")
        self.assertEqual(dr.remote_path_expr("~/a b/folio"), "~/'a b/folio'")
        self.assertEqual(dr.remote_path_expr("/opt/folio"), "/opt/folio")


class Deploy(unittest.TestCase):
    def deployer(self, remote):
        return dr.Deployer("host", "~/.local/bin/folio", remote.run, log=lambda _: None)

    def test_sends_as_new_name_checks_and_moves(self):
        remote = FakeRemote()
        before, after = self.deployer(remote).deploy("/b/folio", "0.13.0", DIGEST)
        self.assertEqual((before, after), ("0.10.0", "0.13.0"))
        scp = [c for c in remote.calls if c[0] == "scp"][0]
        self.assertEqual(scp[-2:], ["/b/folio", "host:~/.local/bin/folio.new"])
        self.assertIn(
            "chmod +x ~/.local/bin/folio.new && mv ~/.local/bin/folio.new ~/.local/bin/folio",
            remote.commands(),
        )

    def test_hash_mismatch_stops_before_replacing(self):
        remote = FakeRemote(digest="cd" * 32)
        with self.assertRaises(dr.Failed) as e:
            self.deployer(remote).deploy("/b/folio", "0.13.0", DIGEST)
        self.assertIn("一致しません", str(e.exception))
        self.assertFalse(any(c.startswith("chmod") for c in remote.commands()))
        self.assertIn("rm -f ~/.local/bin/folio.new", remote.commands())
        self.assertEqual(remote.version, "0.10.0")

    def test_failed_send_leaves_the_old_one(self):
        remote = FakeRemote(fail={"scp"})
        with self.assertRaises(dr.Failed):
            self.deployer(remote).deploy("/b/folio", "0.13.0", DIGEST)
        self.assertEqual(remote.version, "0.10.0")

    def test_first_install_and_version_check(self):
        remote = FakeRemote(before=None)
        before, after = self.deployer(remote).deploy("/b/folio", "0.13.0", DIGEST)
        self.assertEqual((before, after), (None, "0.13.0"))
        remote = FakeRemote(after="0.12.0")
        with self.assertRaises(dr.Failed) as e:
            self.deployer(remote).deploy("/b/folio", "0.13.0", DIGEST)
        self.assertIn("違います", str(e.exception))


if __name__ == "__main__":
    unittest.main()
