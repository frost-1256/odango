# odango shell integration for fish (loaded from vendor_conf.d): marks
# prompts and command output (OSC 133). fish reports the directory itself.
if set -q ODANGO_FISH_XDG_DATA_DIRS
    if test -n "$ODANGO_FISH_XDG_DATA_DIRS"
        set -gx XDG_DATA_DIRS $ODANGO_FISH_XDG_DATA_DIRS
    else
        set -e XDG_DATA_DIRS
    end
    set -e ODANGO_FISH_XDG_DATA_DIRS
end
status is-interactive; or exit 0

function __odango_prompt --on-event fish_prompt
    printf '\e]133;A\a'
end
function __odango_preexec --on-event fish_preexec
    printf '\e]133;C\a'
end
function __odango_postexec --on-event fish_postexec
    printf '\e]133;D;%s\a' $status
end

# Remote hosts do not have odango's terminfo entry: ssh gets the common one.
if test "$TERM" = xterm-odango; and not functions -q ssh
    function ssh --wraps ssh
        TERM=xterm-256color command ssh $argv
    end
end
