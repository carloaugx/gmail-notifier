# Gmail Notifier

**Another Gmail Notifier for Linux** — a lightweight standalone application written in **native Rust** with zero C `-dev` build dependencies.

<p align="center">
  <img src="assets/screenshots/dock.png" alt="Gmail Notifier icon running on Linux Dock" width="240" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="assets/screenshots/settings.png" alt="Gmail Notifier Settings (GNOME Adwaita Light)" width="420" />
</p>

## Features

- **Dock unread badge** via D-Bus (`com.canonical.Unity.LauncherEntry`, supported by Dash to Panel, Dash to Dock, Ubuntu Dock, KDE Plasma, Plank, Cinnamon)
- **Clean Chrome + Gmail Dock hover preview** — keeps the app visibly running on the Dock while showing a clean stylized browser preview on hover (never exposing Settings or OAuth credentials)
- **Minimalist System Tray icon** (`StatusNotifierItem`) — crisp monochrome envelope with a Discord-style red dot when unread emails arrive, plus a quick context menu (*Open Gmail*, *Check now*, *Settings*, *Quit*)
- **Clickable native desktop notifications with system alert sound** (`org.freedesktop.Notifications` + Freedesktop sound theme `message-new-instant`), plus a one-click **Test notification & sound** button
- **Fast live Gmail API polling** — single real-time `in:inbox is:unread` query with optional **Primary inbox only** filter (ignores Promotions, Social & Updates) and parallel metadata fetching for new emails
- **Secure OAuth2 + PKCE login** in your browser (`gmail.readonly` read-only scope, `0600` local token storage)
- **GNOME Adwaita Light / Dark styling** — automatically follows your desktop color scheme (via XDG Desktop Portal / `gsettings`), uses your system sans-serif regular & bold fonts, features a compact tabbed Settings UI (`General | Account | Desktop`) with Adwaita pill switches, rounded CSD headerbars, and Papirus-inspired flat icons
- **AppImage (Gear Lever ready) & Flatpak** packaging included

## Modular Architecture

Core logic is cleanly separated from the UI (`src/lib.rs`), making it easy to swap the frontend (e.g. Tauri, GTK4, Iced) or add multi-account / IMAP IDLE support later:

- `src/config.rs` — Configuration (`~/.config/gmail-notifier/config.json`) and OAuth2 tokens (`tokens.json`, created atomically with `0600` permissions)
- `src/gmail/` — OAuth2 PKCE flow + Gmail REST API client (`messages` live query + parallel metadata fetch)
- `src/desktop/` — Dock badge (`dock.rs`), Notifications (`notify.rs`), System Tray (`tray.rs`), Procedural icons (`icon.rs`), Gear Lever / Flatpak / `.desktop` integration (`integration.rs`)
- `src/ipc.rs` — Single-instance D-Bus service (`io.github.gmail_notifier.App`) and daemon/UI IPC
- `src/monitor.rs` — Async background monitoring loop
- `src/ui.rs` — Dock preview card & dedicated Settings dialog (Adwaita Light/Dark CSD)

---

## 1. Google Cloud OAuth2 Setup (One-Time)

1. Go to [Google Cloud Console](https://console.cloud.google.com/) and create a new project (e.g. `gmail-notifier-personal`).
2. Under **APIs & Services → Library**, search for **Gmail API** and click **Enable**.
3. Go to **APIs & Services → OAuth consent screen** (or **Google Auth Platform → Audience**):
   - User type: **External** (keeping the app in **Testing** mode requires no Google verification).
   - Add your Gmail address under **Test users**.
4. Go to **Credentials → Create Credentials → OAuth client ID**:
   - Application type: **Desktop app**.
   - Click **Create** and download the JSON file (`client_secret_...json`), or copy the `Client ID` and `Client Secret`.

---

## 2. Build & Run from Source

```bash
cargo build --release
./target/release/gmail-notifier
```

On first launch (when not yet signed in), the **Settings** dialog opens automatically:
1. Paste the contents of your downloaded `client_secret_*.json` (or enter `Client ID` and `Client Secret` manually).
2. Click **Sign in with Google (Browser)** and grant read-only Gmail access.
3. Click **Save settings** and close Settings — monitoring continues in the Dock and System Tray.

### CLI Options

- `gmail-notifier` — Start the app (minimized in the Dock if already signed in)
- `gmail-notifier --settings` — Open the Settings dialog
- `gmail-notifier --check` — Trigger an immediate email check
- `gmail-notifier --quit` — Stop Gmail Notifier
- `gmail-notifier --install-desktop` — Install/update the Dock `.desktop` entry and icon
- `gmail-notifier --uninstall-desktop` — Remove the Dock `.desktop` entry, icon, and autostart

---

## 3. Packaging: AppImage & Flatpak

### AppImage (Recommended with Gear Lever)

```bash
./packaging/build-appimage.sh
```

Produces `target/Gmail_Notifier-x86_64.AppImage`.
1. Open the `.AppImage` with **Gear Lever** (drag & drop or *Right-click → Open With → Gear Lever*) and click **Move to the app menu**.
2. Pin **Gmail Notifier** to your Dock — the app automatically matches Gear Lever's `.desktop` entry so the pinned icon, running indicator, and unread badge stay unified without duplicates.

### Flatpak (Single-File `.flatpak` Bundle)

```bash
./packaging/build-flatpak.sh
flatpak install --user target/Gmail_Notifier-x86_64.flatpak
```

A standard `flatpak-builder` manifest is also included at `packaging/io.github.gmail_notifier.App.yml`.

> **Note for stock GNOME (Debian/Fedora):**
> - To display **Dock unread badges**, enable **Dash to Panel** or **Dash to Dock** (or Ubuntu Dock).
> - To display the **System Tray icon**, enable **AppIndicator and KStatusNotifierItem Support**.

## License

MIT — see [LICENSE](LICENSE).
