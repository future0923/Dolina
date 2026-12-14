// Keep the original OpenCode command working.
process.argv.splice(2, 0, "opencode");
await import("./verify-search.mjs");
