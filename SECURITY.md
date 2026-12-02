# Security

## Reporting a vulnerability

Please report it privately: on this repository's **Security** tab, choose **Report a vulnerability**. Do not open a public issue for it.

Say what you found, how to reproduce it, and which version (Help → About). A report about the agents is welcome too: for example a note, web clip or mail that makes an agent write outside `brain/` or `inbox/`, read a note marked `ai: never`, or send text to a model or tool it should not.

Only the newest release gets fixes. The app tells you about a newer one if "Check for updates automatically" is on, or when you press "Check for updates" in Help → About.

## What the app does to limit damage

- Agents write only in `brain/` and `inbox/`. Every run is recorded and can be undone in one step.
- In chat, the agent asks before each write. A tool from an outside MCP server needs your approval for each call.
- A note marked `ai: never` is never sent to a model. Note text is passed to the model as data, fenced off from its instructions.
- No account, no telemetry. Every network connection is listed in [docs/what-leaves-your-computer.md](docs/what-leaves-your-computer.md).
- The developer bridge used for testing is compiled into debug builds only. The release build does not contain it.

## Dependencies

Dependencies are checked against the public advisory databases (npm audit and OSV for the Rust crates) before a release. Last check: 2026-12-02. What remained, and why it was accepted:

| Package | Advisory | Why it stays for now |
|---|---|---|
| `katex` 0.16 | Prototype pollution that already exists can bypass trust settings (low) | Needs another bug first; the fix is a major version (0.18) |
| `zip` 2.x / 0.6 | Extraction and symlink flaws, parser differences | The app never calls `extract()`. It reads entries itself, strips `..` from names and does not create links. A malformed archive can at worst stop an import |
| `calamine`, `lopdf`, `quick-xml` | Crashes or slow parsing on malformed spreadsheets, PDFs or XML | Only when you import such a file yourself; the import stops |
| `rmcp` 1.x (MCP server) | Problems in the HTTP transport and the OAuth client | The app starts the MCP server over stdio only. The HTTP mode (`--transport http`) runs only if you start it by hand; keep it on localhost and use `--auth-token` |
| `git2` 0.19 | Undefined behaviour in `Remote::list`, blame hunks and buffers | Those calls are not used |
| `libsqlite3-sys` 0.30 | A SQLite flaw | The database is the app's own search index of your notes, not files from elsewhere |
| `chrono`, `unsafe-libyaml`, `proc-macro-error`; `glib`, `zbus`, `zvariant` | Unmaintained notices | Not a known flaw. The last three are Linux-only and not in the Windows build |
