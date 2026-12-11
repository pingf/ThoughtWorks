#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$DIR"

mkdir -p bin
if [ -f "$DIR/../nova" ]; then
  cp "$DIR/../nova" bin/nova
  chmod +x bin/nova
else
  echo "Error: $DIR/../nova not found" >&2
  exit 1
fi

echo "Packaged native Envision Nova external plugin in: $DIR"
echo "  - plugin.toml (id = \"envision-nova\", name = \"Envision Nova\", driver = \"nova\", command = \"bin/nova\")"
echo "  - bin/nova"
echo ""
echo "Install into ThoughtWorks IDE:"
echo "  1. Copy or symlink '$DIR' into your ThoughtWorks plugins directory"
echo "  2. Set NOVA_TOKEN (user JWT) in Settings › Agents › Envision Nova (Environment)"
