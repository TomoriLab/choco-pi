# Authentication

[한국어](../ko/authentication.md)

Sign in to a model provider from a Pi session with `/login`:

```text
/login openai
/login anthropic
/login synthetic
/login xai
/login google
/login google-ai-ultra
```

Pi stores credentials outside the repository. Do not copy credential files into Git.

Pi has built-in logins for Anthropic, OpenAI, xAI, and Google, including the [Google AI Ultra plan](#google-ai-ultra-plan). choco-pi adds a Synthetic provider and discovers Callstack Apex models from [`apex-provider.json`](../../profile/extensions/apex-provider.json). Its Google Antigravity provider is [disabled](#google-antigravity-disabled).

`/login openai` is Pi's "Sign in with ChatGPT" for the provider `openai` (api.openai.com). The legacy `openai-codex` provider, which uses the chatgpt.com backend, is still available if you opt in with `/login openai-codex`. With an `openai` sign-in:

- Fast mode is accepted but has no effect; it is never sent.
- Daybreak is unavailable.
- Server-side compaction is never attempted; local compaction runs instead.
- Native `web_run` search is unavailable; web search goes through `choco-pi-web-search`.
- `imagegen` and `view_image` resolve `openai` credentials, but neither has been verified against the live service.

Pi's built-in `xai` provider (Grok) signs in with `/login xai`, using a SuperGrok or X Premium subscription, or reads the `XAI_API_KEY` environment variable. Fast mode applies only to `xai/grok-4.7` on api.x.ai.

## Google AI Ultra plan

Pi 1.9 has a built-in sign-in for the Google AI Ultra plan, served by the `google-ai-ultra` provider. Run `/login google-ai-ultra`, or run `/login` and choose **Sign in with an account**, then **Google AI Ultra plan**. Continue in the browser with the Google account that has the plan, allow access, and pick a model with `/model`.

- Models: Gemini 4 Hydrogen, Gemini 4 Neon, Gemini 4 Carbon, and Gemini 3.5 Flash-Lite (`google-ai-ultra/gemini-4-hydrogen`, `google-ai-ultra/gemini-4-neon`, `google-ai-ultra/gemini-4-carbon`, and `google-ai-ultra/gemini-3.5-flash-lite`).
- The plan includes a monthly allowance for Gemini models in Pi, shared by all four models. When it is used up, Pi stops and shows Google's message, with the reset time when Google sends one.
- Google ends the sign-in after 7 days. Pi then asks you to run `/login` again.
- Requests on the plan follow Google's [Unpaid Services terms](https://ai.google.dev/gemini-api/terms#unpaid-services): Google may log and review prompts and responses.
- choco-pi's Gemini 4 model guidance applies to Hydrogen, Neon, and Carbon on both `google-ai-ultra` and `google`.

To use a Gemini API key instead, choose **Google** under API keys in `/login` (or run `/login google`), or set `GEMINI_API_KEY`. Those requests go through Pi's built-in `google` provider and are billed to the key.

## Google Antigravity (disabled)

choco-pi no longer loads its Google Antigravity provider. Google has not officially opened Antigravity to third-party harnesses, and using it through one puts the Google account at risk of suspension. The source stays in [`packages/choco-pi-provider-google-antigravity`](../../packages/choco-pi-provider-google-antigravity), inactive, until Google allows such harnesses.

Without it, `google` is again Pi's built-in Gemini API-key provider, the `google` web search family is [disabled](web-search.md#google-search-disabled), and `/usage` no longer shows a Google row. Reinstalling (`pnpm install:profile`, `choco-pi self setup`, or `choco-pi self update`) removes the package from `packages` in `settings.json` and prints `removed retired package:` with its path. Restart choco-pi afterwards.

If you signed in with Google Antigravity:

1. Run `/logout` and select **Google**. The old sign-in is still stored for the `google` provider and blocks Pi's Gemini API-key provider. Until you remove it, choco-pi shows this warning when a session starts:

   ```text
   Google Antigravity is disabled in choco-pi. Its leftover Google sign-in blocks the Gemini API provider: run /logout and select Google, then set GEMINI_API_KEY or run /login google with an API key.
   ```

2. Sign in with the [Google AI Ultra plan](#google-ai-ultra-plan), or set up a Gemini API key as described above.
3. If you set `<agent directory>/google-antigravity.json` or the `CHOCO_PI_ANTIGRAVITY_*` environment variables, delete them. choco-pi no longer reads them.

## Linux system keyring

The standalone Linux launcher uses [Secret Service](https://specifications.freedesktop.org/secret-service/latest-single/). On Debian, install `libsecret-tools` for [`/usr/bin/secret-tool`](https://manpages.debian.org/unstable/libsecret-tools/secret-tool.1.en.html) and unlock GNOME Keyring or a Secret Service-compatible KWallet. If a lookup fails, `/usr/bin/busctl` checks [both locked and unlocked items](https://specifications.freedesktop.org/secret-service/latest/lookup-attributes.html) before treating an entry as missing.

### GNOME Keyring and KDE KWallet

Run `choco-pi auth keyring-status` to identify the current owner of `org.freedesktop.secrets`. The check recognizes GNOME Keyring (`gnome-keyring-daemon`) and [KDE KWallet](https://github.com/KDE/kwallet/blob/master/README.md) (`ksecretd`). It does not start or unlock a keyring or read credentials.

Only the session's active service handles requests, even if both packages are installed. A Plasma session can use GNOME Keyring. Switching desktops does not copy credentials between keyrings. KWallet must provide Secret Service.

### First launch

Close older sessions first. The launcher stores provider and Figma credentials in the keyring and verifies each item before replacing the original `auth.json` contents with types and references. If the profile has no `auth.json`, it imports `oauth.json` and the `apiKeys` section of `settings.json`. OAuth takes precedence for duplicate providers. An existing index prevents old files from restoring logged-out accounts.

- If a deletion fails after a change, `*.keyring-cleanup.json` retains only item identifiers. Unlock the keyring and restart the launcher or retry the search key operation. Sign in again if an item is confirmed missing.
- The synchronous MCP store keeps AES-256-GCM ciphertext and a key identifier in `mcp-auth.json`. The keyring holds the per-profile key. Model listings and `--no-mcp` skip MCP key access. If another session creates the first login, restart an older session when prompted.
- Web search migrates OpenAI, Exa, Kagi and Datalab keys on activation. For the separate browser extension, save Brave and Exa keys again with `web-search set-key --stdin`.
- The Linux helper migrates its portal token on restore. If persistence fails, new grants stay in memory for the session. Use `/computer-use portal reset` to clear them.

### Custom configuration

Use the first command for the active profile's `models.json` and `mcp.json`. The second targets only the current project's `.pi` directory. Run it only in a trusted project. It does not change which files Pi loads.

```sh
choco-pi auth migrate-keyring
choco-pi auth migrate-keyring --project
```

The migration replaces literal API keys, sensitive headers, OAuth client secrets and recognizable stdio MCP `env` entries such as `*_TOKEN`, `*_API_KEY` and `*_PASSWORD` with Pi's `!command` lookup references. Review custom field names separately. Existing environment and command references stay intact. Linked files are never replaced. Each file commits separately, so a failure on the second leaves the first migrated.

After editing the configuration, run `choco-pi auth migrate-keyring --list-unused`. Check for copies of the reference outside the selected directory before removing a recorded item with `choco-pi auth migrate-keyring --remove-unused <UUID>`. Add `--project` to both commands for project entries.

Moving the profile or resetting the keyring may require a new login. Avoid sharing it with stock Pi or an older launcher. Existing backups and old `.migrated` files stay untouched. The launcher rejects unverified Pi versions before modifying credentials.
