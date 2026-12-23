# Reference

The build generates these pages from the code and from the API description.

- <a href="http-api.html">HTTP API</a> shows each endpoint with its request and
  response fields. A running server shows the same at `/docs`.
- <a href="tracker-plugin.html">Tracker plugin API</a> is the contract a custom
  Tracker plugin implements.
- [HTTP API endpoints](http-api-endpoints.md) lists every endpoint as text,
  so the site search finds the API.
- [MCP tools](mcp-tools.md) lists the tools an agent can call.
- [Command line](cli.md) is the `--help` output of the binary.
- <a href="../rustdoc/index.html">Rust API (rustdoc)</a> is for people who
  change the server.
- [Settings](../docs/configuration.md#settings) lists each environment variable.

```{toctree}
:hidden:
:maxdepth: 1

cli
http-api-endpoints
mcp-tools
```
