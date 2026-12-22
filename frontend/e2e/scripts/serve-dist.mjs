// One command to serve the built dashboard (frontend/dist) for the `ui`
// Playwright project. Plain node: no dev server, no /api proxy — the ui tests
// answer every /api/* call with page.route, so nothing here knows the API.
// The dashboard's own routing is query strings; the auth pages (issue 430) are
// real paths the binary serves with the SPA fallback, so this server answers
// the same path list with index.html — everything else still 404s.
import { createServer } from "node:http";
import { readFile, stat } from "node:fs/promises";
import { extname, join, normalize } from "node:path";

const ROOT = new URL("../../dist", import.meta.url).pathname;
const PORT = Number(process.env.PORT ?? 4173);
const HOST = process.env.HOST ?? "127.0.0.1";

/** The web UI's real paths, served as the SPA exactly as the binary does. */
const SPA_PATHS = ["login", "setup", "account", "admin", "oauth"];

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
};

const server = createServer(async (req, res) => {
  try {
    const url = new URL(req.url ?? "/", `http://${HOST}:${PORT}`);
    let path = normalize(decodeURIComponent(url.pathname)).replace(/^\/+/, "");
    if (req.method !== "GET" && req.method !== "HEAD") {
      res.writeHead(405);
      res.end();
      return;
    }
    if (path === "" || path === ".") path = "index.html";
    // The web UI paths the binary serves with index.html (contract: /login,
    // /setup, /account, /admin/*; PR 3 adds /oauth/authorize).
    if (SPA_PATHS.some((spa) => path === spa || path.startsWith(`${spa}/`))) path = "index.html";
    // Refuse a path that escapes the dist root (issue-less static server).
    const filePath = join(ROOT, path);
    if (!filePath.startsWith(ROOT)) {
      res.writeHead(403);
      res.end();
      return;
    }
    const info = await stat(filePath);
    if (!info.isFile()) {
      res.writeHead(404);
      res.end();
      return;
    }
    const body = await readFile(filePath);
    res.writeHead(200, {
      "Content-Type": MIME[extname(filePath)] ?? "application/octet-stream",
      "Content-Length": body.length,
    });
    res.end(req.method === "HEAD" ? undefined : body);
  } catch {
    if (!res.headersSent) res.writeHead(404);
    res.end();
  }
});

server.listen(PORT, HOST, () => {
  process.stdout.write(`Serving frontend/dist at http://${HOST}:${PORT}\n`);
});
