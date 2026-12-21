#!/usr/bin/env node
// Bootstrap ringan untuk menjalankan binary statis `cel-bot` di panel Pterodactyl/VPS
// tanpa memerlukan toolchain Rust atau API key di server runtime.
import { spawn } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.dirname(fileURLToPath(import.meta.url));
const BIN_PATH = path.join(ROOT, "bin", process.platform === "win32" ? "cel-bot.exe" : "cel-bot");
const VERSION_FILE = path.join(ROOT, "bin", ".cel-version");
const REPO = process.env.CEL_RELEASE_REPO || "";

async function resolveLatestTag(repo) {
  const res = await fetch(`https://github.com/${repo}/releases/latest`, {
    method: "HEAD",
    redirect: "manual",
    signal: AbortSignal.timeout(15_000),
  });
  const loc = res.headers.get("location") || "";
  const tag = loc.split("/").pop()?.trim();
  return tag || null;
}

async function downloadBinary(repo, tag) {
  const asset = process.platform === "win32" ? "cel-bot-windows-x64.exe" : "cel-bot-linux-x64-static";
  const url = tag
    ? `https://github.com/${repo}/releases/download/${tag}/${asset}`
    : `https://github.com/${repo}/releases/latest/download/${asset}`;
  console.log(`[launcher] Mengunduh ${url}...`);
  const res = await fetch(url, { redirect: "follow", signal: AbortSignal.timeout(60_000) });
  if (!res.ok) throw new Error(`Gagal mengunduh binary: HTTP ${res.status}`);
  const buf = Buffer.from(await res.arrayBuffer());
  mkdirSync(path.dirname(BIN_PATH), { recursive: true });
  writeFileSync(BIN_PATH, buf);
  if (process.platform !== "win32") chmodSync(BIN_PATH, 0o755);
  if (tag) writeFileSync(VERSION_FILE, `${tag}\n`);
}

async function ensureBinary() {
  if (!REPO) {
    if (existsSync(BIN_PATH)) return BIN_PATH;
    console.error(`[launcher] Binary tidak ditemukan di ${BIN_PATH} dan CEL_RELEASE_REPO belum diset.`);
    process.exit(1);
  }

  try {
    const latestTag = await resolveLatestTag(REPO);
    const localTag = existsSync(VERSION_FILE) ? readFileSync(VERSION_FILE, "utf8").trim() : "";
    if (!existsSync(BIN_PATH) || (latestTag && latestTag !== localTag)) {
      await downloadBinary(REPO, latestTag);
    }
  } catch (err) {
    if (!existsSync(BIN_PATH)) throw err;
    console.warn(`[launcher] Gagal cek rilis terbaru (${err.message}), lanjut memakai binary lokal.`);
  }
  return BIN_PATH;
}

const bin = await ensureBinary();

function start() {
  const child = spawn(bin, process.argv.slice(2), { cwd: ROOT, stdio: "inherit" });
  child.on("exit", (code) => {
    if (code === 0) {
      console.log("[launcher] Restart bersih diminta, menyalakan ulang dalam 2 detik...");
      setTimeout(start, 2000);
      return;
    }
    process.exit(code ?? 1);
  });
}

start();
