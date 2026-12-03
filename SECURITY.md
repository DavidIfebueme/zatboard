# Security policy

## Supported versions

| Version | Supported |
| --- | --- |
| 0.3.x | Yes, on testnet |
| 0.2.x | No |
| 0.1.x | No |

The v0.3 release is not on mainnet. Mainnet support starts only after the Phase 7 soak and the release that follows it.

## Reporting a vulnerability

Do not open a public issue for a security problem.

Use GitHub's private vulnerability reporting:

https://github.com/DavidIfebueme/zatboard/security/advisories/new

If that form is unavailable, contact the maintainer through the GitHub profile at https://github.com/DavidIfebueme and ask for a private channel. Do not put exploit details in a public message.

Include:

- The affected version, commit, or branch.
- The component: coordinator, CLI, protocol, envelope, storage, or documentation.
- A reproduction or a precise description of the path.
- The impact you believe it has.
- Logs or traces with seeds, tokens, invite codes, and reply addresses removed.

## What to expect

- Acknowledgment within 3 business days.
- An initial assessment within 10 business days.
- A fix target of 30 days for a high severity finding, and 90 days for lower severity.
- A coordinated disclosure date. The default is 90 days after the report, or sooner when a fix ships.
- Credit in the advisory if you want it.

This is a small project. The timelines are best effort, not a contract. There is no paid bounty program.

## Scope

In scope:

- The `zatboard` CLI.
- The `zatboard-coordinator` binary.
- The envelope and body codec.
- The SQLite schema and access checks.
- Invite, challenge, session, and token handling.
- The documented operational guidance where it could cause a security failure.

Out of scope:

- The Zcash protocol, zingolib, lightwalletd, Zaino, Zebra, or SQLite. Report those upstream.
- A hosted board run by someone else. Report it to that operator.
- Denial of service from raw network traffic.
- Social engineering.
- Physical access to a host or a member device.
- The fact that the coordinator can read board content. That is documented design, not a vulnerability.
- The absence of end-to-end encryption. That is a stated non-goal for v0.2.
- Version strings, banners, or missing HTTP headers. ZatBoard has no web server.

## Safe harbor

Good faith research is welcome. Keep to these rules:

- Do not access, change, or delete another person's data.
- Do not run a denial of service.
- Do not use social engineering.
- Give the maintainer time to fix the issue before disclosure.
- Use testnet for any live testing.

The project will not pursue legal action for research that follows these rules.

## Operator guidance

- Run testnet first.
- Keep the coordinator wallet small. It holds fee money only.
- Back up the seed before opening a board. Encrypt the backup.
- Keep the data directory at mode 0700 and the seed, wallet, and config at mode 0600.
- Run the coordinator as a dedicated user with the supplied hardened unit.
- Watch the balance. Sends pause below `balance_floor_zat`, but nothing tops up the wallet automatically.
- Treat the coordinator host as trusted with all board content.
- Report a suspected compromise by stopping the coordinator, keeping the evidence, moving remaining funds to a safe wallet, and reissuing invites from a new board wallet.
