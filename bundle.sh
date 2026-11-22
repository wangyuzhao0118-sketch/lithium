#!/usr/bin/env bash
# 编译 release 版并打包成 SSH Desk.app
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
APP="target/SSH Desk.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp target/release/sshdesk "$APP/Contents/MacOS/sshdesk"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>SSH Desk</string>
  <key>CFBundleDisplayName</key><string>SSH Desk</string>
  <key>CFBundleIdentifier</key><string>local.sshdesk</string>
  <key>CFBundleExecutable</key><string>sshdesk</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>
PLIST
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
echo "已生成：$(pwd)/$APP"
