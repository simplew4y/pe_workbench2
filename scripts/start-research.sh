#!/usr/bin/env bash
# Same Rust service and model configuration as start.sh, isolated UI and data.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$root"

export PE_HOST=127.0.0.1
export PE_PORT="${PE_RESEARCH_PORT:-8790}"
export PE_DATA_DIR="${PE_RESEARCH_DATA:-$root/data_research}"
export PE_WEB_DIR="$root/prototype/research-assistant/dist/desk"

if [[ ! -x prototype/research-assistant/node_modules/.bin/vite ]]; then
    npm --prefix prototype/research-assistant ci
fi
cargo build --locked --release --target-dir "$root/target" -p pe-server
npm --prefix prototype/research-assistant run build:desk
exec "$root/scripts/start.sh"
