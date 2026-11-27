#!/usr/bin/env bash
# 生成发布用的压缩包：target/dist/Lithium-v版本-macos-arm64.zip
#
# 和 bundle.sh 的区别：编译时把本机路径（用户目录、项目目录）替换掉，
# 发出去的程序里不带这些；用单独的编译目录 target/dist，不打乱日常编译缓存。
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="$(pwd)/target/dist"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$HOME/.rustup=/rustup --remap-path-prefix=$(pwd)=/lithium"
./bundle.sh
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
BIN=target/Lithium.app/Contents/MacOS/lithium
# 再确认一遍：程序里不能出现本机用户目录
if strings "$BIN" | grep -q "$HOME"; then
  echo "程序里仍有本机路径，停止发布" >&2
  exit 1
fi
ZIP="target/dist/Lithium-v$VERSION-macos-arm64.zip"
rm -f "$ZIP"
ditto -c -k --keepParent target/Lithium.app "$ZIP"
echo "已生成：$(pwd)/$ZIP"
