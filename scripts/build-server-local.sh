#!/bin/bash
# 在飞牛主机本机（Linux x86_64）构建 bilimusic-server，并统一收口所有构建环境变量。
#
# 背景：主机未安装 webkit2gtk/gtk 的开发头文件，无法直接 cargo build。这里用一份
# 「解包出来的 dev sysroot」提供头文件与 pkg-config 元数据，再用宿主 toolkit 链接。
#
# 用法：
#   ./scripts/build-server-local.sh                 # debug（快，验收用）
#   RELEASE=1 ./scripts/build-server-local.sh       # release（打包用）
#
# 产物：
#   target-linux/debug/bilimusic-server
#   target-linux/release/bilimusic-server
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
WORKSPACE_DIR="$(cd "$ROOT_DIR/.." && pwd)"
SYSROOT="${SYSROOT:-$WORKSPACE_DIR/sysroot}"
RUSTUP_HOME="${RUSTUP_HOME:-$WORKSPACE_DIR/.rustup}"
CARGO_HOME="${CARGO_HOME:-$WORKSPACE_DIR/.cargo}"
export RUSTUP_HOME CARGO_HOME
CARGO="${CARGO:-$CARGO_HOME/bin/cargo}"
export CARGO_TARGET_DIR="$ROOT_DIR/target-linux"
JOBS="${JOBS:-2}"

[ -x "$CARGO" ] || { echo "未找到 cargo：$CARGO" >&2; exit 1; }
[ -d "$SYSROOT/usr/include" ] || { echo "缺少 sysroot：$SYSROOT（需要 usr/include 与 usr/lib/*/pkgconfig）" >&2; exit 1; }

export PKG_CONFIG_PATH="$SYSROOT/usr/lib/x86_64-linux-gnu/pkgconfig:$SYSROOT/usr/share/pkgconfig"
export PKG_CONFIG_SYSROOT_DIR="$SYSROOT"
export PKG_CONFIG_ALLOW_CROSS=1

MODE="debug"
CARGO_ARGS=()
if [ "${RELEASE:-0}" = "1" ]; then
  MODE="release"
  CARGO_ARGS+=(--release)
fi

echo "==> 构建 bilimusic-server（$MODE，-j $JOBS）"
cd "$ROOT_DIR/src-tauri"
"$CARGO" build "${CARGO_ARGS[@]}" --features server --bin bilimusic-server -j "$JOBS"

BIN="$CARGO_TARGET_DIR/$MODE/bilimusic-server"
[ -f "$BIN" ] || { echo "构建完成但没有产物 $BIN" >&2; exit 1; }
file "$BIN" | grep -q 'ELF 64-bit' || { echo "$BIN 不是 Linux ELF 二进制" >&2; exit 1; }
echo "产物：$BIN"
