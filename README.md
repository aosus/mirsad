# Mirsad (مرصاد)

Autonomous AI spam moderation bot for the Aosus community's Matrix rooms (Telegram groups are covered through the Matrix bridge).

Mirsad watches configured rooms, asks an inexpensive **decision model** (via the **OpenRouter Decisions API**, default `perplexity/pplx-decider-v1.2`) whether each message from an untrusted sender is spam, and enforces the result: newcomers posting clear spam are removed and banned; established members are never auto-banned. Any member can reply `/spam` (or mention the bot) to trigger a fresh classification with a public diagnostic.

## How it works

- **Matrix-first.** One Matrix bot account moderates every bridged platform. Bans/redactions propagate through the bridge to Telegram.
- **Prompt-defined behaviour.** The spam criteria live in `config/decision-questions.json`, sent verbatim as the Decisions-API `questions` with the message as `state`. The Rust code only thresholds the returned probabilities (`spam ≥ 0.9` → enforce). Retuning = edit JSON + restart.
- **Two independent trust axes.**
  - *Activity trust* (routine scanning on/off): ≥10 legit messages across ≥3 distinct days (configurable). If the sender's visible room history already meets that bar, trust is granted immediately (fast-track) instead of waiting for prospective counting. Trusted-but-inactive-90-days resumes scanning.
  - *Membership protection* (ban safety): only verified newcomers (join observed after startup, or no visible history at all) can be auto-banned. Everyone else — baseline members, unknown history, or established activity — is protected from automatic permanent bans forever.
- **Exclusions.** `exclusions.user_ids` (exact or `prefix*`) skips admins/bots/bridges, and room staff (moderators/admins/owners by Matrix power level, default ≥50) are skipped automatically — no listing needed.
- **Rose stays authoritative** for Telegram warnings: Mirsad sends the configured warn command through the bridge and keeps no Telegram counters. Matrix-native warnings are counted locally for escalation.
- **SQLite only.** Activity counters, trust/protection flags, enforcement ids (duplicate suppression), Matrix-native warns. Optional private review archive. Every `/spam` report re-runs the model.

## Quick start

```bash
cp config/config.example.toml config/config.toml
cp config/decision-questions.example.json config/decision-questions.json
cp .env.example .env   # then fill in MATRIX_PASSWORD + OPENROUTER_API_KEY
# 1. Edit config.toml (rooms, thresholds, exclusions).
# 2. Tune config/decision-questions.json (the actual spam policy).
# 3. Start in observation mode first (dry_run = true), then go live.
docker compose up --build -d
docker compose logs -f
```

Validate configs without connecting anywhere:

```bash
cargo run -- --config config/config.toml --check-config
```

Without Docker:

```bash
export MATRIX_PASSWORD=... OPENROUTER_API_KEY=sk-or-v1-...
cargo run --release -- --config config/config.toml
```

## Configuration

| File | Purpose | Rebuild to change? |
|---|---|---|
| `config/config.toml` | rooms, model, thresholds, trust, exclusions, Rose, storage | No — restart only |
| `config/decision-questions.json` | the actual classification policy (spam/language/category questions) | No — restart only |
| env (`MATRIX_PASSWORD`, `OPENROUTER_API_KEY`) | secrets | No |

Key knobs: `policy.spam_threshold` / `language_threshold` (default 0.9), `policy.dry_run` (observation mode), `trust.*`, `exclusions.user_ids`, `rose.warn_template` (`{user}` = Telegram numeric id for bridged users, `{reason}` auto-filled).

Switch models with one line (`decider.model`), e.g. `perplexity/pplx-decider-flash-v1.2` for half the input price. Note Flash answers each question independently (billed per question); v1.2 groups questions (state billed once) — see [Grouping questions](https://docs.perplexity.ai/docs/decisions/quickstart).

## Manual reports

Reply to any suspicious message with `/spam` or a mention of the bot. Mirsad re-classifies from scratch and posts a public report: scores, thresholds, category probabilities, trust/protection status, action taken, and why. Repeat reports on the same message never double-punish (rate-limited per reporter, duplicate enforcement suppressed).

## Private Matrix reviews

To enable archival, set both options under `[matrix]` and restart. Choose a private room where **everyone can see deleted content from all monitored rooms**. Mirsad skips routine moderation and public reports in this room.

```toml
mod_room = "!opsroom:aosus.org"
reviewer_ids = ["@moderator:aosus.org"]
review_sample_percent = 0
```

With reviewers enabled, Mirsad saves the source message before enforcement, then posts one Arabic review message per case in the moderator room. This includes spam hits, destructive decisions, manual reports and optional samples of other scans. A failed archive blocks destructive action on that message. A failed post leaves the case in SQLite and logs an error.

React to **Mirsad's review post** even if the source message is gone. Only exact reviewer IDs can act. Mirsad edits that post with the latest review and reviewer.

| Reaction | Effect |
|---|---|
| ✅ or 👍 | Label as spam |
| ❌ or 👎 | Label as legitimate |
| 🤔 | Set aside as uncertain |
| 🔓 or 🕊️ | Undo the corresponding Mirsad ban in the original room |

Labels never punish or unban. The latest label wins. Removing a reaction has no effect. Add another reaction to correct a label. Unlocking preserves the label and cannot restore deleted messages. It requires live mode and a current ban by this bot with the same case-specific reason. If verification fails, check membership manually. Mirsad handles new events after startup sync. If a reaction sent while offline has no acknowledgement, remove it and react again.

**Missed spam:** Before deleting it, an authorized reviewer can reply `/markspam` to the original message. This records a spam label without calling the classifier or punishing the author. Anyone can still use `/spam` for a fresh check under the usual enforcement rules.

**Telegram bridges:** No Telegram token is used. Verify in staging that posts, edits, individual Matrix reaction senders and unbans propagate. Never authorize a shared bridge identity. If the bridge omits reactions, cannot send either unlock emoji or hides the reviewer, react in Matrix directly.

### Export reviewed examples

```bash
umask 077
mirsad --config config/config.toml --export-reviewed > reviewed.jsonl
```

No login or model call is needed. Each line contains one reviewed example, its model input with room and author fields removed, the human label and all recorded runs with model, policy questions, scores, thresholds, protection and enforcement metadata. The result compares the label to the first routine scan. A later report cannot overwrite a miss. Skipped or expired scans yield `no_original_scan`. Uncertain and unreviewed cases are excluded.

Treat SQLite, backups, the moderator room and exports as sensitive. Selected cases, including analyzed images and review history, persist until removed. Other scans retain metadata without message bodies for 30 days with daily cleanup. Review posts show up to 2,400 characters and reference the original Matrix media where available. Exported text and images can still identify people.

For model comparisons, replay the same reviewed examples for both models. Use `review_sample_percent` to include ordinary messages. A dataset dominated by flags and reports cannot estimate room-wide accuracy on its own.

## Deployment checklist (do this before `dry_run = false`)

- [ ] Run 1–2 weeks with `dry_run = true`; review logs + mod-room flags.
- [ ] Verify Matrix bans/redactions propagate to Telegram via your bridge.
- [ ] Verify Telegram replies/mentions reach the bot, and the Rose warn command shape works from Matrix (adjust `rose.warn_template`).
- [ ] Confirm `/spam` reports produce public diagnostics in-room.
- [ ] Confirm excluded admins are never touched.
- [ ] Restart the container and confirm trust state survived (`/data` volume).

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets        # unit + integration (mocked HTTP, temp SQLite)
```

CI (`.github/workflows/ci.yml`) runs fmt, clippy, all tests, a release build, a config smoke test, and a Docker build on every push/PR. `main` should stay green; treat red CI as a merge blocker.

## License

MIT — see [LICENSE](LICENSE).
