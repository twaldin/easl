#!/bin/sh
set -eu
h=$1
name=EaslCefProof
app="$h/$name.app"
frameworks="$app/Contents/Frameworks"
framework="$frameworks/Chromium Embedded Framework.framework"
mkdir -p "$app/Contents/MacOS" "$framework/Versions/A"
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
<key>CFBundleIdentifier</key><string>dev.easl.cefproof$3</string>
<key>CFBundleExecutable</key><string>$2</string>
<key>CFBundleName</key><string>$2</string>
<key>CFBundleDisplayName</key><string>$2</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>13.0</string>
<key>LSUIElement</key><true/>
</dict></plist>
EOF
}
wrapper="$h/build/libcef_dll_wrapper/libcef_dll_wrapper.a"
clang() {
  xcrun --sdk macosx clang++ -arch arm64 -mmacosx-version-min=13.0 \
    -std=c++20 -O2 -fno-exceptions -fno-rtti -I "$h/cef" "$@"
}
clang "$h/src/helper.cc" "$wrapper" -framework Cocoa -o "$h/helper"
clang -fobjc-arc "$h/src/scene.mm" "$wrapper" -framework Cocoa -framework IOSurface -o "$app/Contents/MacOS/$name"
for variant in '' Alerts GPU Plugin Renderer; do
  executable="$name Helper"
  suffix=.helper
  if [ -n "$variant" ]; then
    executable="$executable ($variant)"
    suffix="$suffix.$(printf %s "$variant" | tr '[:upper:]' '[:lower:]')"
  fi
  helper="$frameworks/$executable.app"
  mkdir -p "$helper/Contents/MacOS"
  cp "$h/helper" "$helper/Contents/MacOS/$executable"
  plist "$helper" "$executable" "$suffix"
  codesign --force --sign - "$helper"
done
plist "$app" "$name" ''
codesign --force --sign - "$framework"
codesign --force --sign - "$app"
codesign --verify --deep --strict --verbose=2 "$app"
otool -L "$app/Contents/MacOS/$name" "$h/helper"
shasum -a256 "$app/Contents/MacOS/$name" "$h/helper"
tar -cf "$h/app.tar" -C "$h" "$name.app"
