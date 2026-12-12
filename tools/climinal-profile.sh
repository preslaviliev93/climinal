# Startup file for climinal's Linux shell (busybox sh), run through ENV.
# busybox-w32 turns backslashes into slashes in variables it imports from Windows, so the
# prompt is set here rather than passed in. A PS1 from your own ~/.profile is kept.
case "$PS1" in
'' | '\w \$ ' | '$ ' | '# ')
    PS1='\[\e[1;32m\]\u@\h\[\e[0m\]:\[\e[1;34m\]\w\[\e[0m\]\$ '
    ;;
esac
