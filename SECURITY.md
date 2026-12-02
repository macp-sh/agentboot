# Security Policy

## Threat model

`agentboot` is a live Linux rescue USB stick designed for physical-access
administration and recovery:

- **Physical access is root.** The live system logs into the console as `root`
  with no password. Anyone at the keyboard has full access to the live system
  and the machine's disks.
- **Plaintext configuration slot.** A personalised stick stores your Claude
  OAuth token, saved Wi-Fi passphrases, and SSH public keys in plain text in
  `/AGENTBOOT/SLOT.BIN`. Treat a personalised USB stick like a credential.
- **SSH is off by default.** `sshd` starts only when SSH public keys are
  configured in the slot, and allows public-key authentication only
  (`PasswordAuthentication no`, `PermitRootLogin prohibit-password`). Each boot
  generates fresh SSH host keys.
- **On-stick phone sign-in.** When signing in on the stick, a temporary HTTP
  server listens on port `4815` at an unguessable 96-bit random path on the
  local network. Traffic between the phone and stick is plaintext HTTP on the
  LAN, while the OAuth PKCE `code_verifier` remains on the stick inside
  `claude setup-token` and the exchange with Anthropic happens over HTTPS.
- **Mounting untrusted disks.** `ab-mount` mounts installed systems read-only
  without replaying dirty journals (`ro,noload` / `ro,norecovery` /
  `ro,nologreplay`) and refuses `fstab` paths or symlinks that escape `/mnt`.
- **Host flashing privileges.** `agentboot flash` and `agentboot refresh`
  escalate via `sudo` only for the raw block-device read/write step. Do not
  configure passwordless (`NOPASSWD`) `sudoers` rules for `agentboot`.

## Reporting a vulnerability

Please report security vulnerabilities privately via
[GitHub Security Advisories](https://github.com/macp-sh/agentboot/security/advisories/new)
rather than opening a public issue.
