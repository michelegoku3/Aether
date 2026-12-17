# CREDITS

Aether builds on ideas and code from the projects below. Their licenses are
included in this folder. **Please keep these credits when using, modifying or
redistributing Aether** (see `LICENSE.txt`).

---

## SteaMidra (SFF) — by Midrag

- **Repository:** https://github.com/Midrags/SFF
- **Used for:** architectural inspiration for the Steam Lua/manifest workflow
  (stplug-in lua handling, manifest pinning, depot management, build-id based
  version switching, Steamless integration patterns).
- **License:** GNU General Public License v3 — see `SFF_LICENSE.txt`.

---

## LuaTools — by LuaTools contributors

- **Repository:** https://github.com/madoiscool/LuaTools
- **Used for:** the optional lua.tools account integration, including the
  Supabase PKCE login flow and authenticated manifest-package download model.
- **License:** MIT — see `LUATOOLS_LICENSE.txt`.

---

## Steamless — by atom0s

- **Repository:** https://github.com/atom0s/Steamless
- **Used for:** the bundled Steamless tool that removes SteamStub DRM from
  game executables (binary + CLI shipped under `AetherDesk/src-tauri/ExternalTools/Steamless/`).
- **License:** Creative Commons Attribution-NonCommercial-NoDerivatives 4.0
  International — see `STEAMLESS_LICENSE.txt`.

---

## UCOnline2 — by LukeWarmSodas

- **Repository:** https://github.com/LukeWarmSodas/uc-online2
- **Used for:** the bundled UCOnline2 Steam API emulator (binaries shipped
  under `AetherDesk/src-tauri/ExternalTools/UCOnline2/`) and the online
  multiplayer enablement flow in AetherDesk.
- **License:** public-domain (Unlicense-style) with a strict no-selling
  clause — see `UCO2_LICENSE.txt`.

---

## Ludusavi — by Matthew T. Kennerly (mtkennerly)

- **Repository:** https://github.com/mtkennerly/ludusavi
- **Used for:** optional on-demand PC game save discovery, backup and restore
  in AetherDesk's cloud/local save backup workflow.
- **License:** MIT — see `LUDUSAVI_LICENSE.txt`.

---

## rclone — by Nick Craig-Wood and contributors

- **Repository:** https://github.com/rclone/rclone
- **Used for:** optional on-demand cloud storage transport powering AetherDesk's
  cloud backup and restore sync.
- **License:** MIT — see `RCLONE_LICENSE.txt`.

---

*Additional tools and libraries used by Aether have their own licenses in
their respective repositories; this folder covers the projects Aether was
directly inspired by or bundles.*
