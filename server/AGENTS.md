# server/

A separate crate with its own workspace and lock: a Cloudflare Worker
(`npx wrangler deploy`). Desktop cargo commands and CI never build this
directory. Audio never passes through the relay — only small JSON control
messages do. Its end-to-end smoke test is the standalone `server/smoke`
crate, run against `npx wrangler dev`.
