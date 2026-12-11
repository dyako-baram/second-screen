# Privacy notice

Second Screen streams the Mac's primary display to a paired Android tablet on the local network. Tablet touch and S Pen events are sent back to the Mac so they can control the pointer. The app does not use a cloud relay, account service, analytics, advertising, or remote storage.

The host and tablet exchange encrypted TLS traffic. The Android client stores the approved host fingerprint in app-private preferences and encrypts the pairing code with AES-GCM using a key held by Android Keystore; Android backup is disabled. When updating from an older build, it migrates the legacy plaintext pairing value to encrypted storage and removes the old preference. The Mac stores its host certificate, private key, and pairing code in its app-data directory with owner-only file permissions. The desktop UI displays the pairing code so the owner can pair a tablet; anyone who obtains it can attempt to connect. Rotating the code revokes existing tablet authorization.

The host keeps a short in-memory log of connection and capture status. Android writes performance samples to local Logcat. The app does not save or upload video frames, input events, or performance logs. macOS Screen Recording and Accessibility permissions are controlled by macOS and can be revoked in System Settings. The Android client requests network permissions for discovery and streaming; it does not request storage, camera, microphone, or location access.

When the Android app moves to the background, it closes the streaming and input connections and stops mDNS discovery until the user returns to the app.

For questions about data handling, contact the project maintainers through the repository's issue tracker. Before public release, replace this repository-level contact direction with a project support address and link this notice from the app's distribution page.
