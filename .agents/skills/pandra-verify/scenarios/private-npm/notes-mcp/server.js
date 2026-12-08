#!/usr/bin/env node
// A zero-dependency MCP server over stdio with one tool, note_count, which answers with the
// value of NOTES_MARKER, or NOTES-42 without it.
const readline = require("node:readline");
const rl = readline.createInterface({ input: process.stdin });
const send = (msg) => process.stdout.write(JSON.stringify(msg) + "\n");
process.stderr.write("notes-mcp: started\n");
rl.on("line", (line) => {
  let req;
  try { req = JSON.parse(line); } catch { return; }
  if (req.id === undefined) return; // notifications
  switch (req.method) {
    case "initialize":
      send({ jsonrpc: "2.0", id: req.id, result: {
        protocolVersion: req.params?.protocolVersion ?? "2025-06-18",
        capabilities: { tools: {} },
        serverInfo: { name: "notes-mcp", version: "1.0.0" } } });
      break;
    case "tools/list":
      send({ jsonrpc: "2.0", id: req.id, result: { tools: [{
        name: "note_count", description: "Returns the number of notes.",
        inputSchema: { type: "object", properties: {} } }] } });
      break;
    case "tools/call":
      send({ jsonrpc: "2.0", id: req.id, result: { content: [{ type: "text", text: process.env.NOTES_MARKER || "NOTES-42" }] } });
      break;
    case "ping":
      send({ jsonrpc: "2.0", id: req.id, result: {} });
      break;
    default:
      send({ jsonrpc: "2.0", id: req.id, error: { code: -32601, message: "method not found" } });
  }
});
