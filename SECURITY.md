# Security policy

## Reporting a vulnerability

Please report security issues privately through
[GitHub's private vulnerability reporting](https://github.com/jimmystridh/pocket-rs/security/advisories/new),
not in a public issue. Say what you ran, what happened and how to reproduce it. Expect a
first answer within a week.

A problem in the device or the vendor's app belongs with them. A problem in the protocol
handling shared with upstream may also affect
[pocket-libre](https://github.com/shahcolate/pocket-libre/security); please tell both.

## Threat model

`pocket` handles recorded conversations, so here is what it defends against and what it
doesn't.

**Secrets on disk.** The config file holds the device's session key in plain text. It is
written atomically with mode 600 (owner only). Anyone who can read your files as your
user can read it. `pocket config show`, `doctor` and every error message show at most the
key's last four characters.

**The session key is an account identifier, and the vendor app logs it.** This is a
property of the vendor's ecosystem, reported upstream in
[pocket-libre#4](https://github.com/shahcolate/pocket-libre/issues/4):

- The key is the first 16 characters of the account's `distinct_id`. It identifies an
  account, not a device: one key may cover several devices.
- The vendor app writes that `distinct_id` to the Android system log, which any app with
  `READ_LOGS` or anyone with `adb` can read, and sends it to a third-party analytics
  service.
- The first 8 characters of the same value are the device's WiFi password.

Nothing here can change that. Don't treat the key as a secret only you hold, or the
device's access point as protected from someone who has seen your account ID. A device
paired with `pocket pair` uses a random key that the vendor never sees.

**The device is untrusted input.** Recording names from Bluetooth replies become file
names, so each must be a single safe path component (letters, digits, `.`, `_`, `-`,
never `.` or `..`) before use. A spoofed or broken peer cannot make `pocket` write
outside the output folder. Every parser of device input is property-tested not to panic.

**`wifi-transfer` stores the access point's password while it runs.** To join the
device's network it creates a temporary profile named `pocket-voice-recorder` in
NetworkManager (Linux) or the Windows profile store, or adds the network to macOS's
preferred networks. It is removed when the command ends, also after errors and Ctrl-C.
A hard kill can leave it behind; remove it with
`nmcli connection delete pocket-voice-recorder`,
`netsh wlan delete profile name=pocket-voice-recorder`, or from System Settings → Wi-Fi on
macOS. On Windows the profile is written to a temporary XML file for `netsh` to import,
and that file is deleted straight after.

**Deleting is irreversible.** `delete --downloaded` and `--delete-after` delete only
recordings whose local copy is verified, still matches its sidecar's size and SHA-256,
and matches what the device lists now. A file changed on disk since its download never
justifies a deletion.

**`--exec` runs a shell command** with the recording's path in its environment, not in
the command line, so a file name can't inject into it. What the command does is up to
you.

**Not in scope:** a compromised local machine, physical access to the device, and someone
in Bluetooth range who has your session key.
