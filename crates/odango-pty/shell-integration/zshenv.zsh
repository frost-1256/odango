# odango: loaded as $ZDOTDIR/.zshenv to set up shell integration.
# Put the user's ZDOTDIR back, run their .zshenv, then load the integration.
if [[ -n "${ODANGO_ZDOTDIR+x}" ]]; then
  builtin export ZDOTDIR="$ODANGO_ZDOTDIR"
  builtin unset ODANGO_ZDOTDIR
else
  builtin unset ZDOTDIR
fi
typeset _odango_integration="${${(%):-%x}:A:h}/odango.zsh"
{
  [[ ! -r "${ZDOTDIR-$HOME}/.zshenv" ]] || builtin source -- "${ZDOTDIR-$HOME}/.zshenv"
} always {
  if [[ -o interactive && -r "$_odango_integration" ]]; then
    builtin source -- "$_odango_integration"
  fi
  builtin unset _odango_integration
}
