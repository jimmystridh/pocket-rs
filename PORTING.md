# Porting notes

This crate ports the device-facing parts of
[pocket-libre](https://github.com/shahcolate/pocket-libre) at the commit pinned in
[`upstream.toml`](upstream.toml). This file records where each upstream piece went, which
upstream tests have a Rust counterpart, and every deliberate difference in behaviour.

`cargo xtask porting-check` fails when an upstream test at the pinned commit is missing
from the [Tests](#tests) table, so the table is complete by construction.

## Divergences

Behaviour that differs from upstream on purpose. Each row says why.

| Area | Upstream | Here | Why |
|------|----------|------|-----|
| Retried download | A refused session key is retried like any failure. | A refused key ends the download at once (`Error::KeyRejected`). | The device never changes its mind about a key; retrying only costs three connections and six seconds. |
