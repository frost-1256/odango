# odango shell integration for zsh: marks prompts and command output
# (OSC 133) and reports the working directory (OSC 7).
[[ -o interactive ]] || builtin return 0
(( ${+_odango_hooked} )) && builtin return 0
typeset -g _odango_hooked=1
typeset -gi _odango_running=0

_odango_precmd() {
  builtin local st=$?
  if (( _odango_running )); then
    builtin print -n "\e]133;D;${st}\a"
    _odango_running=0
  fi
  builtin local dir=${PWD//\%/%25}
  builtin print -n "\e]7;file://${HOST}${dir// /%20}\a\e]133;A\a"
}

_odango_preexec() {
  builtin print -n "\e]133;C\a"
  _odango_running=1
}

builtin autoload -Uz add-zsh-hook
add-zsh-hook precmd _odango_precmd
add-zsh-hook preexec _odango_preexec

# Remote hosts do not have odango's terminfo entry: ssh gets the common one.
if [[ $TERM == xterm-odango ]] && ! (( ${+functions[ssh]} )); then
  ssh() { TERM=xterm-256color command ssh "$@"; }
fi
