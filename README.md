<div align="center">

# agentboot

**Boot any machine into Claude Code.**

A USB stick that boots any x86 PC straight into Claude Code, online and signed
in, with disk, recovery and boot-repair tools on board.

<img src=".github/readme/boot-menu.png" width="49%" alt="The agentboot boot menu: a round mint mascot under a starry sky, the agentboot wordmark, and a menu with Start, Start in text mode and Firmware setup">
<img src=".github/readme/console.png" width="49%" alt="The agentboot console: the machine's network, Claude sign-in, SSH and disks, a numbered menu starting with Start Claude Code, and a countdown into Claude Code">

</div>

## Make a stick

You need macOS or Linux, [Rust](https://rustup.rs), Docker (the image build
runs in a privileged `linux/amd64` container) and a USB stick you are happy to
erase.

```sh
git clone https://github.com/macp-sh/agentboot && cd agentboot
cargo install --path crates/cli
agentboot build --personalise
agentboot flash dist/agentboot-<version>-amd64-personal.iso
```

`--personalise` adds your Claude token (a one-time approval in your browser),
the Wi-Fi networks your computer has saved and, optionally, your SSH key.
`flash` lists only removable disks and checks the stick after writing.

> [!WARNING]
> A personalised stick holds your Claude token and Wi-Fi passwords in plain
> text. Treat it like a key.

## On boot

The boot menu starts by itself, then the console shows the machine's network,
disks and sign-in. If there is no network it opens Wi-Fi; if there is no token
it shows a QR code so you can sign in from your phone. Then it counts down
into Claude Code, which is told to look before it touches anything and to say
what each change to a disk will do before it makes it. `ab-mount` unlocks and mounts the machine's installed
system read-only; the full tool list is in
[`image/packages.txt`](image/packages.txt).

Tokens last a year. `agentboot refresh` updates a written stick without
reflashing. Every prompt has a flag for scripted use: see `agentboot help`.

The build uses the Claude Code release the image was tested with; set
`CLAUDE_CODE_VERSION` to build with another.

## How it works

The base image is generic: it holds an empty 16 KiB slot file, and
personalising writes your details into a copy of it, so nothing personal is in
the published image or this repository. It is built on Ubuntu 24.04 and boots
through Ubuntu's signed boot chain, so it works with Secure Boot on.

## Development

`cargo test --workspace` needs `xorriso` (the slot tests build a real ISO):
`brew install xorriso` or `apt install xorriso`.

## Licence

[MIT](LICENSE). Not affiliated with Anthropic; Claude Code is used under
[Anthropic's terms](https://www.anthropic.com/legal).
