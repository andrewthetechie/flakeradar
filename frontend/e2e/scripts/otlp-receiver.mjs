// A tiny fake OTLP/HTTP receiver for the e2e project. It accepts the three
// signal paths, answers 200 with an empty protobuf body, and appends each raw
// request body as hex to the file the telemetry spec decodes. It has no
// dependencies and listens only on loopback.
import { appendFileSync, mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { dirname } from "node:path";

const file = process.argv[2];
const port = Number(process.argv[3] ?? 14318);
if (!file) throw new Error("usage: otlp-receiver.mjs <output-file> [port]");
mkdirSync(dirname(file), { recursive: true });
writeFileSync(file, "");

const server = createServer((request, response) => {
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    if (request.method === "GET" && request.url === "/health") {
      response.writeHead(204);
      response.end();
      return;
    }
    const body = Buffer.concat(chunks);
    appendFileSync(
      file,
      `${JSON.stringify({ path: request.url ?? "", body: body.toString("hex") })}\n`,
    );
    response.writeHead(200, { "content-type": "application/x-protobuf" });
    response.end();
  });
});

server.listen(port, "127.0.0.1", () => {
  process.stdout.write(`otlp-receiver listening on 127.0.0.1:${port}\n`);
});

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => server.close(() => process.exit(0)));
}
