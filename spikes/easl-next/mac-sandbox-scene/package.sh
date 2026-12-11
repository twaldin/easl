#!/bin/sh
set -eu
h=$1
src=$h/src
name=EaslMacSandboxScene
app="$h/$name.app"
broker="$h/EaslCefProof.app"
frameworks="$broker/Contents/Frameworks"
framework="$frameworks/Chromium Embedded Framework.framework"
mkdir -p "$app/Contents/MacOS" "$broker/Contents/MacOS" "$framework/Versions/A"
cp -R "$h/cef/Release/Chromium Embedded Framework.framework/." "$framework/Versions/A/"
ln -sfn A "$framework/Versions/Current"
for entry in 'Chromium Embedded Framework' Libraries Resources; do
  ln -sfn "Versions/Current/$entry" "$framework/$entry"
done
plist() {
  cat > "$1/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.easl.sandboxscene$3</string>
<key>CFBundleExecutable</key><string>$2</string>
<key>CFBundleName</key><string>$2</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>13.0</string>
<key>LSUIElement</key><true/>
</dict></plist>
EOF
}
wrapper="$h/cef-build/libcef_dll_wrapper/libcef_dll_wrapper.a"
clang() {
  xcrun --sdk macosx clang++ -arch arm64 -mmacosx-version-min=13.0 \
    -std=c++20 -O2 -fno-exceptions -fno-rtti -I "$h/cef" "$@"
}
clang "$src/cef/helper.cc" "$wrapper" -framework Cocoa -o "$h/cef-helper"
clang -fobjc-arc "$src/cef/broker.mm" "$wrapper" -framework Cocoa -framework IOSurface -o "$broker/Contents/MacOS/EaslCefProof"
for variant in '' Alerts GPU Plugin Renderer; do
  executable='EaslCefProof Helper'
  suffix=.cef.helper
  if [ -n "$variant" ]; then
    executable="$executable ($variant)"
    suffix="$suffix.$(printf %s "$variant" | tr '[:upper:]' '[:lower:]')"
  fi
  helper="$frameworks/$executable.app"
  mkdir -p "$helper/Contents/MacOS"
  cp "$h/cef-helper" "$helper/Contents/MacOS/$executable"
  plist "$helper" "$executable" "$suffix"
  codesign --force --sign - "$helper"
done
plist "$broker" EaslCefProof .cef
codesign --force --sign - "$framework"
codesign --force --sign - "$broker"
plist "$app" "$name" ''
cp "$h/target/release/easl-mac-sandbox-scene" "$app/Contents/MacOS/$name"
codesign --force --sign - "$app"
codesign --verify --deep --strict --verbose=2 "$app"
codesign --verify --deep --strict --verbose=2 "$broker"
otool -L "$app/Contents/MacOS/$name" "$broker/Contents/MacOS/EaslCefProof" "$h/cef-helper"
(cd "$h" && shasum -a 256 "$name.app/Contents/MacOS/$name" "EaslCefProof.app/Contents/MacOS/EaslCefProof" > app.sha256)
(cd "$h" && tar -cf app.tar "$name.app" EaslCefProof.app app.sha256)
