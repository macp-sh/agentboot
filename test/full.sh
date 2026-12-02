#!/bin/sh
# Build the ISO, then boot-test it with UEFI Secure Boot and with BIOS.
# Arguments go to `agentboot build`: `test/full.sh --patch` for a quick rebuild.
# Needs Rust, Docker, KVM, qemu-system-x86, ovmf and openssh-client
# (an x86 Linux machine). Logs go to build.log, boot-uefi.log and boot-bios.log;
# test/full.done marks the end.
cd "$(dirname "$0")/.." || exit 1
rm -f test/full.done
cargo build --release -q -p agentboot -p agentboot-boottest
target/release/agentboot build "$@" > build.log 2>&1; built=$?; echo "exit $built" >> build.log
# a failed build stops here, rather than boot-testing an older ISO
if [ "$built" -ne 0 ]; then touch test/full.done; exit 1; fi
rm -rf test-output
# the newest build, full or quick (-patch)
iso=$(ls -t dist/agentboot-*-amd64.iso dist/agentboot-*-amd64-patch.iso 2>/dev/null | head -1)
target/release/boot-test "$iso" > boot-uefi.log 2>&1; echo "exit $?" >> boot-uefi.log
target/release/boot-test "$iso" --bios > boot-bios.log 2>&1; echo "exit $?" >> boot-bios.log
touch test/full.done
