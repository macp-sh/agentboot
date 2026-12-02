# Interactive bash on the stick: a prompt in the theme's colours, completion,
# a longer shared history and a few colour aliases. Kept small so Claude Code,
# which runs commands through this shell, sees a predictable environment.
# dash and other sh read profile.d too, and the rest is bash only.
[ -n "$BASH_VERSION" ] || return 0
case $- in *i*) ;; *) return 0 2>/dev/null || exit 0 ;; esac
[ -r /usr/share/bash-completion/bash_completion ] && . /usr/share/bash-completion/bash_completion
HISTSIZE=10000 HISTFILESIZE=20000 HISTCONTROL=ignoreboth
shopt -s histappend checkwinsize
# Ctrl+S would pause the terminal until Ctrl+Q (XON/XOFF flow control),
# which looks exactly like a frozen shell.
stty -ixon 2>/dev/null
alias ls='ls --color=auto' ll='ls -lah --color=auto' grep='grep --color=auto' ip='ip -color=auto'
__ab_prompt() {
  local code=$? mint='\[\e[38;2;166;250;214m\]' muted='\[\e[38;2;154;168;204m\]' red='\[\e[38;2;255;138;138m\]' off='\[\e[0m\]' extra=''
  [ "$code" -ne 0 ] && extra=" ${red}✗ ${code}${off}"
  case $PWD in /mnt|/mnt/*) findmnt -n -o OPTIONS /mnt 2>/dev/null | grep -qw ro && extra="$extra ${muted}(ro)${off}" ;; esac
  PS1="${mint}\u@\h${off} ${muted}\w${off}${extra} ${mint}›${off} "
  history -a
}
# First, so it sees the last command's status; agentboot.sh adds to the rest.
PROMPT_COMMAND="__ab_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
