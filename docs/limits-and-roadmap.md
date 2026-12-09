# Known limits and roadmap

## Known limits

- **One platform.** The memory service installs on Ubuntu 24.04 LTS on x86-64
  only. Agents on other systems can connect over HTTPS.
- **One owner per install.** There are no shared or team memories yet.
- **One Search and one Ranking model**, both through OpenRouter. Each model
  needs its own measured recall cut-offs before it can be offered.
- **Vendor request formats are tested against stand-ins.** The OpenAI, Gemini,
  Grok and Anthropic adapters and the Codex sign-in are tested against local
  stand-in servers that follow each vendor's published API. A model whose API
  differs from its vendor's usual one fails its live test and is not applied.
- **No cost figures for vendor keys.** Vendors report tokens, not money, so the
  Usage page counts those calls but cannot say what they cost. Your vendor's
  billing page is the bill.
- **Automatic capture needs hooks.** Gemini CLI and Grok CLI use memory only
  on purpose, through MCP. Codex has no end-of-session hook, so its capture
  runs with each new prompt.
- **Certificates are not renewed for you.** If you install your own
  certificate, paste its replacement before it runs out; the guide warns three
  weeks ahead.
- **Evidence takes time.** Usefulness scores need at least 100 graded recalls
  in seven days, the benchmark needs 20 decisively graded recalls, and the
  on/off comparison needs 30 finished sessions in each group. A new install
  shows "not available yet", with the reason, until then.
- **Upgrades go forward.** An upgrade backs up the database and applies schema
  updates. Going back to an older release means restoring that backup.

## Roadmap

- ARM64 builds for the same Ubuntu release.
- More Search and Ranking models, each with measured recall cut-offs.
- Published benchmark and usefulness results for each release as they
  accumulate ([quality and results](quality-and-results.md)).

Suggestions and bug reports are welcome as
[GitHub issues](https://github.com/TrickTicAI/brainory/issues).

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
