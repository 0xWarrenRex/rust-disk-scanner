#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src" cargo build --release

APP_DIR="dist/RustDisk.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp target/release/disk-scanner "$APP_DIR/Contents/MacOS/RustDisk"
chmod +x "$APP_DIR/Contents/MacOS/RustDisk"

cat > "$APP_DIR/Contents/Info.plist" << 'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>RustDisk</string>
    <key>CFBundleDisplayName</key>
    <string>RustDisk</string>
    <key>CFBundleIdentifier</key>
    <string>com.rustdisk.scanner</string>
    <key>CFBundleVersion</key>
    <string>0.1.0</string>
    <key>CFBundleExecutable</key>
    <string>RustDisk</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

echo "✅ macOS 应用包已生成: $APP_DIR"
