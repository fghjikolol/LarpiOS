# Blacktop's ipsw: its release, or Homebrew's (slower).
mkdir -p "$RUNNER_TEMP/tool"
if gh release download -R blacktop/ipsw -p '*macOS_x86_64.tar.gz' -D "$RUNNER_TEMP/tool" 2> /dev/null ||
    gh release download -R blacktop/ipsw -p '*macOS_universal.tar.gz' -D "$RUNNER_TEMP/tool" 2> /dev/null; then
    f=$(find "$RUNNER_TEMP/tool" -name 'ipsw_[0-9]*.tar.gz' | head -1)
    tar -xzf "$f" -C "$RUNNER_TEMP/tool" ipsw && sudo mv "$RUNNER_TEMP/tool/ipsw" /usr/local/bin/ipsw
fi
command -v ipsw > /dev/null && ipsw version > /dev/null 2>&1 || brew install blacktop/tap/ipsw 2>&1 | tail -2
