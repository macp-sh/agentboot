# The Claude token, written at boot by ab-boot or by the console's sign-in.
[ -r /run/agentboot/claude.env ] && . /run/agentboot/claude.env
# Interactive bash reads it again before each prompt, so a shell opened before
# a later sign-in on the console still gets the token. Appended, so the
# prompt's own PROMPT_COMMAND (agentboot-prompt.sh) keeps running.
if [ -n "$BASH_VERSION" ]; then
  case $- in
    *i*) PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND;}[ -r /run/agentboot/claude.env ] && . /run/agentboot/claude.env" ;;
  esac
fi
# The text console's first login opens the shared session, like the kiosk does.
if [ "$(tty)" = /dev/tty1 ] && [ -z "$TMUX" ]; then exec /usr/local/bin/ab-session; fi
