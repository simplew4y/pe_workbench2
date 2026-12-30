#!/usr/bin/env bash
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$repo_root"

# .env.local 只提供配置值；逐行读取，全程不执行文件中的 shell 代码。
if [[ -L .env.local ]]; then
    printf '%s\n' '请在仓库根目录使用普通文件 .env.local。' >&2
    exit 1
fi
if [[ -f .env.local ]]; then
    line_number=0
    while IFS= read -r line || [[ -n $line ]]; do
        line_number=$((line_number + 1))
        line=${line%$'\r'}
        [[ $line =~ ^[[:space:]]*(#.*)?$ ]] && continue
        if ! [[ $line =~ ^[[:space:]]*(export[[:space:]]+)?([A-Za-z_][A-Za-z0-9_]*)=(.*)$ ]]; then
            printf '.env.local 第 %d 行需要 NAME=value。\n' "$line_number" >&2
            exit 1
        fi
        name=${BASH_REMATCH[2]}
        value=${BASH_REMATCH[3]}
        case "$name" in
            PI_MODEL|ASR_API_KEY|PYTHON_BIN|ANYSEARCH_API_KEY) continue ;;
            AUTODL_BASE_URL|AUTODL_API_KEY|PE_DEFAULT_MODEL|\
            PE_HOST|PE_PORT|PE_DATA_DIR|PE_WEB_DIR|PE_MODEL|PE_API_STYLE|PE_ENDPOINT|PE_API_KEY|DEEPSEEK_API_KEY|PE_QWEN4_BASE_URL|\
            PE_ASYNC_CHAT_AUDIT|PE_FULL_CHAT_REVIEW|PE_ENABLE_WEB|PE_PUBLIC_DNS_FALLBACK|PE_SCHEDULER_INTERVAL_MS|PE_ASR_ENABLED|PE_ASR_API_BASE|PE_ASR_API_KEY) ;;
            *) printf '.env.local 第 %d 行的变量不属于工作台服务配置。\n' "$line_number" >&2; exit 1 ;;
        esac
        if [[ $value == \"* || $value == \'* ]]; then
            quote=${value:0:1}
            if [[ ${#value} -lt 2 || $value != *"$quote" ]]; then
                printf '.env.local 第 %d 行的引号未闭合。\n' "$line_number" >&2
                exit 1
            fi
            value=${value:1:${#value}-2}
        fi
        if [[ -z ${!name+x} ]]; then
            export "$name=$value"
        fi
    done < .env.local
fi

server="$repo_root/target/release/pe-server"
if [[ ! -x $server ]]; then
    printf '%s\n' '首次启动，正在使用本机 Cargo 缓存构建 pe-server…'
    cargo build --offline --locked --release --target-dir "$repo_root/target" -p pe-server
fi
if [[ -x .venv/bin/python3 ]]; then
    export PATH="$repo_root/.venv/bin:$PATH"
fi
# pe-server 绑定成功后打印实际地址，传入 --port 0 时也能得到正确端口。
exec "$server" \
    --host "${PE_HOST:-127.0.0.1}" --port "${PE_PORT:-8787}" \
    --data-dir "${PE_DATA_DIR:-$repo_root/data_rs}" --web-dir "${PE_WEB_DIR:-$repo_root/web}" "$@"
