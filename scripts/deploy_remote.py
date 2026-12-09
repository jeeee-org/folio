#!/usr/bin/env python3
"""folioを、Rustの無いリモートのLinuxへ入れ替える。

手順（どれかで失敗したら、その場で止まり、先のfolioは元のまま）:
  1. musl向けに静的リンクでビルドする（glibcの古いマシンでも動くように）
  2. 先の今の版を読む
  3. 別名（<置き場>.new）で送る（fbを開いたままでも失敗しないように）
  4. 先で中身のハッシュを照合し、`mv`で置き換える
  5. 先で`folio --version`を読み、手元でビルドした版と同じか確かめる

送り先（sshの宛先）は公開リポに書かない。次の順で決める:
  --host の指定 > 環境変数 FOLIO_REMOTE > リポ直下の .deploy-remote（git管理外。1行目が宛先）

例:
  scripts/deploy_remote.py              # .deploy-remote の宛先へ
  scripts/deploy_remote.py --dry-run    # 何をするかだけ出す
  scripts/deploy_remote.py --host myserver --path '~/bin/folio'
"""

import argparse
import hashlib
import os
import shlex
import subprocess
import sys

TARGET = "x86_64-unknown-linux-musl"
DEFAULT_PATH = "~/.local/bin/folio"
SSH_OPTIONS = ["-o", "ClearAllForwardings=yes", "-o", "ConnectTimeout=10"]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOST_FILE = os.path.join(ROOT, ".deploy-remote")


class Failed(Exception):
    """入れ替えを止める誤り（理由は利用者に出す）。"""


def resolve_host(arg, env, host_file):
    """送り先を決める。--host > 環境変数FOLIO_REMOTE > .deploy-remoteの1行目。"""
    if arg:
        return arg
    if env.get("FOLIO_REMOTE"):
        return env["FOLIO_REMOTE"]
    try:
        with open(host_file, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if line and not line.startswith("#"):
                    return line
    except FileNotFoundError:
        pass
    raise Failed(
        "送り先が分かりません。--host で指定するか、環境変数FOLIO_REMOTEか、"
        f"{os.path.relpath(host_file, ROOT)} の1行目にsshの宛先を書いてください"
    )


def parse_version(text):
    """`folio 0.13.0`から`0.13.0`を取る。読めなければNone。"""
    parts = text.strip().split()
    if len(parts) == 2 and parts[0] == "folio":
        return parts[1]
    return None


def remote_path_expr(path):
    """先のシェルに渡すパス。`~/`はそのまま展開させ、残りは引用する。"""
    if path.startswith("~/"):
        return "~/" + shlex.quote(path[2:])
    return shlex.quote(path)


class Deployer:
    """入れ替えの手順。外のコマンドは`run`（引数の並びを受け、(終了コード, 標準出力)を返す）で呼ぶ。"""

    def __init__(self, host, path, run, log=print):
        self.host = host
        self.path = path
        self.run = run
        self.log = log

    def ssh(self, command):
        return self.run(["ssh", *SSH_OPTIONS, self.host, command])

    def build(self):
        code, _ = self.run(["cargo", "build", "--release", "--target", TARGET])
        if code != 0:
            raise Failed("ビルドに失敗しました（rustup target add " + TARGET + " が要るかもしれません）")
        binary = os.path.join(ROOT, "target", TARGET, "release", "folio")
        code, out = self.run([binary, "--version"])
        version = parse_version(out) if code == 0 else None
        if version is None:
            raise Failed(f"ビルドしたfolioの版を読めません: {out.strip()}")
        return binary, version

    def deploy(self, binary, version, digest):
        dest = remote_path_expr(self.path)
        new = remote_path_expr(self.path + ".new")
        code, out = self.ssh(f"{dest} --version")
        before = parse_version(out) if code == 0 else None
        self.log(f"先の今の版: {before or '（無い・読めない）'}")

        code, _ = self.run(["scp", "-q", *SSH_OPTIONS, binary, f"{self.host}:{self.path}.new"])
        if code != 0:
            raise Failed("送れませんでした（先のfolioは元のまま）")
        code, out = self.ssh(f"sha256sum {new}")
        theirs = out.split()[0] if code == 0 and out.split() else ""
        if theirs != digest:
            self.ssh(f"rm -f {new}")
            raise Failed(f"送った中身が一致しません（手元 {digest[:12]}… 先 {theirs[:12] or '読めない'}…）。先のfolioは元のまま")
        code, _ = self.ssh(f"chmod +x {new} && mv {new} {dest}")
        if code != 0:
            raise Failed("置き換えられませんでした（先に .new が残っているかもしれません）")
        code, out = self.ssh(f"{dest} --version")
        after = parse_version(out) if code == 0 else None
        if after != version:
            raise Failed(f"置き換えた後の版が {after} で、ビルドした {version} と違います")
        return before, after


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def real_run(argv):
    """コマンドを動かす。ビルドの経過は画面に流し、標準出力だけ受け取る。"""
    done = subprocess.run(argv, cwd=ROOT, stdout=subprocess.PIPE, text=True)
    return done.returncode, done.stdout


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--host", help="sshの宛先（~/.ssh/configの名前など）")
    p.add_argument("--path", default=DEFAULT_PATH, help=f"先の置き場（既定 {DEFAULT_PATH}）")
    p.add_argument("--dry-run", action="store_true", help="ビルドだけして、送らずに手順を出す")
    args = p.parse_args(argv)
    try:
        host = resolve_host(args.host, os.environ, HOST_FILE)
        deployer = Deployer(host, args.path, real_run)
        binary, version = deployer.build()
        digest = sha256(binary)
        print(f"ビルドした版: {version}（{digest[:12]}…）")
        if args.dry_run:
            print(f"送り先: {host}:{args.path}（--dry-runなので送らない）")
            return 0
        before, after = deployer.deploy(binary, version, digest)
        print(f"入れ替えました: {host} の folio {before or '（無し）'} → {after}")
        return 0
    except Failed as e:
        print(f"止めました: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
