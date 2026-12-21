#!/usr/bin/env bash
# Check for Updates が読む latest.json を標準出力に書く。release.yml の publish ジョブが、draft から
# 落とした更新本体 (隣に <名前>.sig を置く) を渡して呼ぶ。
#
#   scripts/make-latest-json.sh <version> <download-base-url> <tauri.conf.json> <macOS .app.tar.gz> <Windows -setup.exe>
#
# 更新本体の URL は <download-base-url>/<ファイル名>。macOS は universal の 1 つを aarch64 / x86_64 の
# 両方に載せる (プラグインは自分の arch のキーしか見ない)。
#
# 書く前に、各 .sig を tauri.conf.json の plugins.updater.pubkey で本体ごと検証する。署名した秘密鍵と
# アプリに焼き込む公開鍵の取り違えは、tauri-cli では警告だけでビルドが通る。そのまま公開すると、その版を
# 入れた人は以後どの更新も署名検証で入れられない。
#
# tauri-action の includeUpdaterJson を使わないのは、matrix の各 leg が draft の latest.json を
# 読んで足して上げ直す (ロックなし) ので、2 つがほぼ同時に終わると片方の platform が消えるから。
set -euo pipefail

if [ $# -ne 5 ]; then
  echo "Usage: $0 <version> <download-base-url> <tauri.conf.json> <macOS .app.tar.gz> <Windows -setup.exe>" >&2
  exit 1
fi

node - "$@" <<'NODE'
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");
const [version, base, confPath, macFile, winFile] = process.argv.slice(2);

// プラグインは base64 を厳密に読む (パディング必須、改行不可)。Node のデコードは寛容なので、
// 読み直して同じ文字列に戻る正規の形だけを通す
const strictBase64 = (b64, what) => {
  const bytes = Buffer.from(b64, "base64");
  if (b64.length === 0 || bytes.toString("base64") !== b64) throw new Error(`${what} is not canonical base64`);
  return bytes;
};

// minisign の鍵・署名は、tauri では「テキスト全体を base64 にしたもの」で受け渡される
const lines = (b64, what) => {
  const text = strictBase64(b64, what).toString("utf8");
  const out = text.replace(/\r/g, "").split("\n").filter((l) => l.length > 0);
  if (!out[0] || !out[0].startsWith("untrusted comment:")) throw new Error(`${what} is not a minisign box`);
  return out;
};

const pubkey = JSON.parse(fs.readFileSync(confPath, "utf8"))?.plugins?.updater?.pubkey;
if (typeof pubkey !== "string") throw new Error(`${confPath} has no plugins.updater.pubkey`);
// 公開鍵: "Ed" (2) + key id (8) + Ed25519 公開鍵 (32)
const pk = strictBase64(lines(pubkey.trim(), "plugins.updater.pubkey")[1] ?? "", "the pubkey's key line");
if (pk.length !== 42 || pk.subarray(0, 2).toString() !== "Ed") {
  throw new Error("plugins.updater.pubkey is not a minisign Ed25519 public key");
}
const keyId = pk.subarray(2, 10);
const publicKey = crypto.createPublicKey({
  key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pk.subarray(10)]),
  format: "der",
  type: "spki",
});

const entry = (file, suffix) => {
  const name = path.basename(file);
  if (!name.endsWith(suffix)) throw new Error(`${file} is not a ${suffix} file`);
  const signature = fs.readFileSync(`${file}.sig`, "utf8").trim();
  const [, sigLine, trustedLine, globalLine] = lines(signature, `${name}.sig`);
  // 署名: アルゴリズム (2、"ED" は BLAKE2b-512 で prehash) + key id (8) + Ed25519 署名 (64)
  const sig = strictBase64(sigLine ?? "", `${name}.sig's signature line`);
  if (sig.length !== 74) throw new Error(`${name}.sig has no valid signature line`);
  const algorithm = sig.subarray(0, 2).toString();
  if (!sig.subarray(2, 10).equals(keyId)) {
    throw new Error(
      `${name} is signed with key ${sig.subarray(2, 10).toString("hex")}, ` +
        `but plugins.updater.pubkey is key ${keyId.toString("hex")}`,
    );
  }
  const data = fs.readFileSync(file);
  const message =
    algorithm === "ED" ? crypto.createHash("blake2b512").update(data).digest()
    : algorithm === "Ed" ? data
    : null;
  if (!message) throw new Error(`${name}.sig uses an unknown algorithm ${algorithm}`);
  if (!crypto.verify(null, message, publicKey, sig.subarray(10))) {
    throw new Error(`${name}.sig does not verify against ${name}`);
  }
  // プラグインは trusted comment に掛かる署名も確かめるので、ここでも見る
  if (!trustedLine?.startsWith("trusted comment: ") || !globalLine) {
    throw new Error(`${name}.sig has no trusted comment`);
  }
  const trusted = Buffer.from(trustedLine.slice("trusted comment: ".length));
  const global = strictBase64(globalLine, `${name}.sig's global signature line`);
  if (!crypto.verify(null, Buffer.concat([sig.subarray(10), trusted]), publicKey, global)) {
    throw new Error(`${name}.sig: the trusted comment signature does not verify`);
  }
  // プラグインは trusted comment に version: があり、latest.json の version と違うと入れない
  // (無い署名は受け入れる。tauri-cli の bundler は付ける)
  const signedVersion = trusted
    .toString("utf8")
    .split("\t")
    .find((field) => field.startsWith("version:"))
    ?.slice("version:".length);
  if (signedVersion !== undefined && signedVersion.replace(/^v+/, "") !== version.replace(/^v+/, "")) {
    throw new Error(`${name} was signed for version ${signedVersion}, not ${version}`);
  }
  return { signature, url: `${base.replace(/\/+$/, "")}/${encodeURIComponent(name)}` };
};

const mac = entry(macFile, ".app.tar.gz");
const win = entry(winFile, "-setup.exe");
const manifest = {
  version,
  pub_date: new Date().toISOString(),
  platforms: {
    "darwin-aarch64": mac,
    "darwin-x86_64": mac,
    "windows-x86_64": win,
  },
};
process.stdout.write(JSON.stringify(manifest, null, 2) + "\n");
NODE
