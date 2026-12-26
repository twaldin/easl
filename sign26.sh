# The keychain steps of desktop-release.yml with a certificate made here, then the tools it uses.
set -euxo pipefail
sw_vers; xcode-select -p; xcodebuild -version; xcrun notarytool --version; xcrun --find stapler
cd "$RUNNER_TEMP"
cat > c.cnf <<'C'
[req]
distinguished_name=dn
x509_extensions=v3
prompt=no
[dn]
CN=Developer ID Application: Rehearsal (AAAAAAAAAA)
[v3]
basicConstraints=critical,CA:false
keyUsage=critical,digitalSignature
extendedKeyUsage=critical,codeSigning
C
/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -keyout k.pem -out c.pem -days 2 -config c.cnf
/usr/bin/openssl pkcs12 -export -inkey k.pem -in c.pem -out made.p12 -passout pass:rehearsal
sudo security add-trusted-cert -d -r trustRoot -p codeSign -k /Library/Keychains/System.keychain c.pem
EASL_CERT_P12=$(base64 < made.p12) EASL_CERT_PASSWORD=rehearsal
keychain="$RUNNER_TEMP/signing.keychain-db"; password="$(uuidgen)"
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$password" "$keychain"
printf %s "$EASL_CERT_P12" | base64 --decode > "$RUNNER_TEMP/cert.p12"
security import "$RUNNER_TEMP/cert.p12" -k "$keychain" -P "$EASL_CERT_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -k "$password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
identity="$(security find-identity -v -p codesigning "$keychain" | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -n 1)"
[ -n "$identity" ]
gh run download 51968276589 -R twaldin/easl -n easl-desktop-macos-26 -D dl
ditto -x -k dl/easl-desktop-macos-arm64.zip app
for f in easld zmx; do codesign --force --options runtime --timestamp --sign "$identity" "app/easl-desktop.app/Contents/MacOS/$f"; done
codesign --force --options runtime --timestamp --sign "$identity" app/easl-desktop.app
codesign --verify --deep --strict --verbose=2 app/easl-desktop.app
codesign -dvv app/easl-desktop.app 2>&1 | grep -E 'Authority|Timestamp|flags'
"$GITHUB_WORKSPACE/clients/desktop/packaging/notarize-macos.sh" --dry-run dl/easl-desktop-macos-arm64.zip dry.zip
security delete-keychain "$keychain"
