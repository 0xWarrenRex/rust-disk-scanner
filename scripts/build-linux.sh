#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
# Ubuntu/Debian 首次编译前如缺少系统库，可执行：
# sudo apt-get install -y libgtk-3-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libgl1-mesa-dev

RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src" cargo build --release
mkdir -p dist
cp target/release/disk-scanner dist/RustDisk
chmod +x dist/RustDisk
tar -czf dist/RustDisk-linux-x64.tar.gz -C dist RustDisk

echo "✅ Linux 可执行文件已生成: dist/RustDisk (打包: dist/RustDisk-linux-x64.tar.gz)"
