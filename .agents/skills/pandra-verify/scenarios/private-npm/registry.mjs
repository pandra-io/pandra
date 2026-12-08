#!/usr/bin/env node
// A stand-in for a private npm registry that requires a token.
// usage: node registry.mjs PORT TOKEN TARBALL_DIR LOG_FILE
// Serves the packuments and tarballs of the packages in TARBALL_DIR (files named as `npm pack`
// names them, such as acme-private-zz9-notes-mcp-1.0.0.tgz) only to requests with
// `Authorization: Bearer TOKEN`; answers 401 without it, and 404 for any other name. Logs each
// request as a JSON line {time, method, path, auth} to LOG_FILE, auth being "ok", "wrong", or
// "none". Prints `listening PORT` with the port it bound once it accepts connections, so PORT 0
// picks a free one.
import { createServer } from "node:http";
import { readdirSync, readFileSync, appendFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const [port, token, dir, logFile] = process.argv.slice(2);
if (!port || !token || !dir || !logFile) {
  console.error("usage: node registry.mjs PORT TOKEN TARBALL_DIR LOG_FILE");
  process.exit(2);
}

// name -> { versions: { version: { file, bytes, manifest } } }
const packages = {};
for (const file of readdirSync(dir).filter((f) => f.endsWith(".tgz"))) {
  const bytes = readFileSync(join(dir, file));
  const manifest = JSON.parse(
    execFileSync("tar", ["-xzOf", join(dir, file), "package/package.json"]).toString(),
  );
  packages[manifest.name] ??= { versions: {} };
  packages[manifest.name].versions[manifest.version] = { file, bytes, manifest };
}

const log = (entry) => appendFileSync(logFile, JSON.stringify({ time: new Date().toISOString(), ...entry }) + "\n");

const server = createServer((req, res) => {
  const header = req.headers.authorization;
  const auth = header === undefined ? "none" : header === `Bearer ${token}` ? "ok" : "wrong";
  const path = decodeURIComponent(req.url.split("?")[0]);
  log({ method: req.method, path, auth });
  const host = req.headers.host;
  // /@scope/name, or /@scope/name/-/file.tgz
  const tarball = path.match(/^\/(.+)\/-\/([^/]+\.tgz)$/);
  const name = tarball ? tarball[1] : path.slice(1);
  const pkg = packages[name];
  if (!pkg) {
    res.writeHead(404, { "content-type": "application/json" });
    return res.end(JSON.stringify({ error: "Not found" }));
  }
  if (auth !== "ok") {
    res.writeHead(401, { "content-type": "application/json", "www-authenticate": "Bearer" });
    return res.end(JSON.stringify({ error: "authentication required" }));
  }
  if (tarball) {
    const found = Object.values(pkg.versions).find((v) => v.file === tarball[2]);
    if (!found) { res.writeHead(404); return res.end(); }
    res.writeHead(200, { "content-type": "application/octet-stream" });
    return res.end(found.bytes);
  }
  const versions = {};
  for (const [version, v] of Object.entries(pkg.versions)) {
    versions[version] = {
      ...v.manifest,
      dist: {
        tarball: `http://${host}/${name}/-/${v.file}`,
        shasum: createHash("sha1").update(v.bytes).digest("hex"),
        integrity: "sha512-" + createHash("sha512").update(v.bytes).digest("base64"),
      },
    };
  }
  const latest = Object.keys(versions).sort().at(-1);
  res.writeHead(200, { "content-type": "application/json" });
  res.end(JSON.stringify({ name, "dist-tags": { latest }, versions }));
});
server.listen(Number(port), "127.0.0.1", () => console.log(`listening ${server.address().port}`));
