#!/usr/bin/env bash
# 编译 release 版并打包成 Lithium.app（有 assets/AppIcon.icns 时一起打进去）
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
APP="target/Lithium.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "${CARGO_TARGET_DIR:-target}/release/lithium" "$APP/Contents/MacOS/lithium"
cp LICENSE "$APP/Contents/Resources/LICENSE"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ICON=""
if [ -f assets/AppIcon.icns ]; then
  cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
  ICON="<key>CFBundleIconFile</key><string>AppIcon</string>"
fi
# 内置字体编译进了程序，许可证（SIL OFL）随 App 一起分发
for d in assets/fonts/*/; do
  name=$(basename "$d")
  mkdir -p "$APP/Contents/Resources/FontLicenses/$name"
  cp "$d"/LICENSE* "$d"/OFL* "$APP/Contents/Resources/FontLicenses/$name/" 2>/dev/null || true
done
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Lithium</string>
  <key>CFBundleDisplayName</key><string>Lithium</string>
  <key>CFBundleIdentifier</key><string>local.lithium</string>
  <key>CFBundleExecutable</key><string>lithium</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  $ICON
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>
PLIST
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
echo "已生成：$(pwd)/$APP"
