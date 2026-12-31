# Signing Boxolotl

Without a certificate, `install.sh` signs Boxolotl for the Mac it runs on. That is
enough to use it there. With an Apple developer account it gets better:

- **A Developer ID signature.** Every new version counts as the same program, so
  macOS does not have to ask again for permissions that you gave an older one.
- **Notarization.** Apple checks the app, and after that it opens on every Mac
  without a warning and without `install.sh`.

Both happen on your Mac. The private key and your Apple password stay in its
keychain. Do not put them in this repository or on another computer.

## Once: the certificate

You need the paid [Apple Developer Program](https://developer.apple.com/programs/),
as its Account Holder.

1. Open **Keychain Access** (find it with Spotlight). Choose **Keychain Access >
   Certificate Assistant > Request a Certificate from a Certificate Authority**.
2. Enter your email address and a name, such as "Boxolotl". Leave the CA's address
   empty, choose **Saved to disk** and click **Continue**. This also makes the
   private key.
3. On [developer.apple.com](https://developer.apple.com/account/resources/certificates/list),
   click **+** next to Certificates. Under Software select **Developer ID**, click
   **Continue** and choose **Developer ID Application**. If it asks for a Sub-CA,
   take the newest (G2).
4. Choose the file from step 2, click **Continue**, then **Download**.
5. Double-click the downloaded file. This has to show your name now:

   ```sh
   security find-identity -v -p codesigning
   ```

   If it shows no valid identity, also install **Developer ID - G2** from
   [Apple's certificate page](https://www.apple.com/certificateauthority/). Xcode
   does that by itself, but you do not need Xcode.

`install.sh` finds the certificate by itself. macOS asks for the password of your Mac
the first time it uses the key: click **Always Allow**. At the end you see "Signed
by Developer ID Application: ...".

## Once: Apple's check

1. Install Apple's command line tools, if you do not have them:

   ```sh
   xcode-select --install
   ```

2. Make an app-specific password on [account.apple.com](https://account.apple.com)
   under **Sign-In and Security > App-Specific Passwords**.
3. Give it to Apple's tool, which keeps it in your keychain. When it asks for the
   path to an API key, press Return to use your Apple Account instead. Your team's
   ID is in your developer account under **Membership details**.

   ```sh
   xcrun notarytool store-credentials boxolotl
   ```

## For a release

In the folder of the download:

```sh
bash notarize.sh
```

This signs the app, sends it to Apple, waits for the answer and puts a file such as
`Boxolotl-0.1.0-12.zip` into Downloads. Only a build for others needs this.
