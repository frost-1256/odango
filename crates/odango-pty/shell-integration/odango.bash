# odango shell integration for bash, loaded through $ENV by `bash --posix`:
# leave POSIX mode, load the usual startup files, then mark prompts and
# command output (OSC 133) and report the working directory (OSC 7).
builtin set +o posix
if [[ -n "${ODANGO_BASH_ENV+x}" ]]; then
  builtin export ENV="$ODANGO_BASH_ENV"
  builtin unset ODANGO_BASH_ENV
else
  builtin unset ENV
fi
if [[ $- == *i* ]]; then
  if [[ -r /etc/bash.bashrc ]]; then builtin source /etc/bash.bashrc; fi
  if [[ -r ~/.bashrc ]]; then builtin source ~/.bashrc; fi
fi

if [[ $- == *i* && -z "${_odango_hooked-}" ]]; then
  _odango_hooked=1
  _odango_first=1
  _odango_prompt() {
    builtin local st=$?
    # `D` after a prompt with no command in between is ignored by odango.
    if [[ -z "$_odango_first" ]]; then builtin printf '\e]133;D;%s\a' "$st"; fi
    _odango_first=
    builtin local dir=${PWD//%/%25}
    builtin printf '\e]7;file://%s%s\a\e]133;A\a' "$HOSTNAME" "${dir// /%20}"
    return $st
  }
  if [[ "$(builtin declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    PROMPT_COMMAND=(_odango_prompt "${PROMPT_COMMAND[@]}")
  else
    PROMPT_COMMAND="_odango_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
  fi
  PS0+=$'\e]133;C\a'
fi

# Remote hosts do not have odango's terminfo entry: ssh gets the common one.
if [[ "$TERM" == xterm-odango ]] && ! builtin declare -F ssh >/dev/null; then
  ssh() { TERM=xterm-256color command ssh "$@"; }
fi
