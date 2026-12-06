# Horizon XR Offline

An unofficial Meta Quest build of Horizon XR with an optional offline player profile.

This fork lets you start the Quest launcher without a Microsoft account and join Minecraft Java servers that explicitly allow offline/cracked clients. It does **not** bypass authentication on online-mode servers and does not grant access to paid services, Realms, or authenticated servers.

## Features

- Play on Meta Quest without signing into a Microsoft account.
- A persistent generated offline username and UUID.
- Support for Minecraft Java Edition 26.3 / protocol 777.
- Automatic Minecraft DNS SRV lookup on Quest, so servers that publish a port can be entered without `:port`.
- Compatibility fallback for offline hosts that omit the trailing login session UUID.
- All normal Horizon XR gameplay and VR features remain available.

## Download

Download the APK from the [latest GitHub release](../../releases/latest).

Install it with ADB:

```bash
adb install -r horizon-quest-offline.apk
```

The APK is ARM64 and requires a Meta Quest device with Android API 32 or newer.

## Using offline multiplayer

1. Start a Minecraft Java server that permits offline-mode players.
2. In Horizon XR, choose **Play offline**.
3. Add the server address.
4. If the server publishes a Minecraft SRV record, the hostname alone is enough. Otherwise include its port, for example `example.org:43391`.

Offline mode is less secure because another player can choose the same username. Only use servers you trust.

## Building the Quest APK

The Quest build scripts are under [`packaging/quest`](packaging/quest). Copy the example environment file and set paths to your own legally obtained Minecraft files, Android SDK, and NDK:

```bash
cp quest-build.env.example .quest-build.env
bash packaging/quest/build_apk.sh
```

Local environment files, Minecraft game files, signing keys, build outputs, and APKs are intentionally excluded from source control.

## Credits and upstream

This repository is an unofficial fork of [ytpk/horizon-xr](https://github.com/ytpk/horizon-xr). Horizon XR and the overwhelming majority of this codebase were created by its upstream contributors. Please use the upstream repository for the original project, documentation, and development history.

Offline/Quest compatibility changes in this fork are maintained separately and are not endorsed by the upstream project, Mojang, Microsoft, or Meta.

Development of the offline and Quest compatibility changes was assisted by [OpenAI Codex](https://openai.com/codex/).

## License

The source retains the upstream license and third-party notices. See [`LICENSE`](LICENSE) and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

Minecraft is a trademark of Microsoft Corporation. This repository does not include Minecraft game files or account credentials.
