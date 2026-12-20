# Gmail Notifier

**Another Gmail Notifier for Linux** — a lightweight standalone application written in **native Rust** with zero C `-dev` build dependencies.
This project was generated using the **[Antigravity](https://antigravity.google/)** AI development tool.



<p align="center">
  <img src="assets/screenshots/dock.png" alt="Gmail Notifier icon running on Linux Dock" height="320" />
  &nbsp;&nbsp;&nbsp;
  <img src="assets/screenshots/settings.png" alt="Gmail Notifier Settings (GNOME Adwaita Light)" height="320" />
</p>

## Features

- **Dock unread badge & live sync** via D-Bus (`com.canonical.Unity.LauncherEntry`, supported by Dash to Panel, Dash to Dock, Ubuntu Dock, KDE Plasma, Plank, Cinnamon) — automatically dismisses desktop notifications once emails are read so GNOME's Notification Center and Dock badge stay in sync
- **Dock context-menu actions** — right-click the Dock icon for **Open Gmail** (`--open-gmail`), **Settings**, **Check Now**, and **Quit**
- **Clean Chrome + Gmail Dock hover preview** — keeps the app visibly running on the Dock while showing a clean stylized browser preview on hover (never exposing Settings or credentials)
- **Minimalist System Tray icon** (`StatusNotifierItem`) — crisp monochrome envelope with a Discord-style red dot when unread emails arrive, plus a quick context menu (*Open Gmail*, *Check now*, *Settings*, *Quit*)
- **Clickable native desktop notifications with system alert sound** (`org.freedesktop.Notifications` + Freedesktop sound theme `message-new-instant`), plus a one-click transient **Test** button
- **Two read-only authentication modes** (switchable in **Account**: **App Password | OAuth2**):
  - **Gmail App Password (IMAP over TLS)** — no Google Cloud project required; connects read-only to `imap.gmail.com:993` (`EXAMINE INBOX` + `BODY.PEEK`), supports **Primary inbox only** (`X-GM-RAW`), and stores the password encrypted in the **Linux system keyring** (`org.freedesktop.secrets` — GNOME Keyring / KeePassXC / KWallet). Write-only in the UI: once saved, it cannot be viewed, only replaced or removed.
  - **OAuth2 + PKCE** — browser sign-in with the `gmail.readonly` scope, single live `in:inbox is:unread` Gmail REST query, parallel metadata fetch, and `0600` local token storage.
- **GNOME Adwaita Light / Dark styling** — automatically follows your desktop color scheme (via XDG Desktop Portal / `gsettings`), uses your system sans-serif regular & bold fonts, features a compact tabbed Settings UI (`General | Account | Desktop`) with Adwaita pill switches, rounded CSD headerbars, an **About** card with version badge & GitHub link, and Papirus-inspired flat icons
- **AppImage (Gear Lever ready) & Flatpak** packaging included

## Modular Architecture

Core logic is cleanly separated from the UI (`src/lib.rs`), making it easy to swap the frontend (e.g. Tauri, GTK4, Iced) or add multi-account / IMAP IDLE support later:

- `src/config.rs` — Configuration (`~/.config/gmail-notifier/config.json`, including `auth_mode`) and OAuth2 tokens (`tokens.json`, created atomically with `0600` permissions). App Passwords are **never** stored in `config.json`.
- `src/secrets.rs` — Linux Secret Service (`org.freedesktop.secrets`) client over `zbus` for encrypted, write-only App Password storage
- `src/gmail/` — OAuth2 PKCE flow (`oauth.rs`), Gmail REST API client (`api.rs`), and read-only IMAP over TLS client (`imap.rs`)
- `src/desktop/` — Dock badge (`dock.rs`), Notifications with auto-reconciliation (`notify.rs`), System Tray (`tray.rs`), Procedural icons (`icon.rs`), Gear Lever / Flatpak / `.desktop` integration (`integration.rs` — ignores orphaned entries with missing `TryExec` targets)
- `src/ipc.rs` — Single-instance D-Bus service (`io.github.gmail_notifier.App`) and daemon/UI IPC
- `src/monitor.rs` — Async background monitoring loop
- `src/ui.rs` — Dock preview card & dedicated Settings dialog (Adwaita Light/Dark CSD)

---

## 1. Account Setup (Choose One)

### Option A: Gmail App Password (Quickest — No Google Cloud Needed)

1. Ensure **2-Step Verification** is enabled on your Google account.
2. Create a 16-character **App Password** at [Google App Passwords](https://myaccount.google.com/apppasswords).
3. Launch Gmail Notifier, open **Settings → Account**, select **App Password**, enter your Gmail address and the 16-character password (spaces are removed automatically), and click **Test & Save**.

Your App Password is verified against `imap.gmail.com:993` and saved directly in your desktop keyring (`org.freedesktop.secrets`). Once saved, it cannot be displayed again in the app — you can only click **Change password** or **Disconnect**.

### Option B: Google Cloud OAuth2 Setup (One-Time)

1. Go to [Google Cloud Console](https://console.cloud.google.com/) and create a new project (e.g. `gmail-notifier-personal`).
2. Under **APIs & Services → Library**, search for **Gmail API** and click **Enable**.
3. Go to **APIs & Services → OAuth consent screen** (or **Google Auth Platform → Audience**):
   - User type: **External** (keeping the app in **Testing** mode requires no Google verification).
   - Add your Gmail address under **Test users**.
4. Go to **Credentials → Create Credentials → OAuth client ID**:
   - Application type: **Desktop app**.
   - Click **Create** and download the JSON file (`client_secret_...json`), or copy the `Client ID` and `Client Secret`.
5. In **Settings → Account**, select **OAuth2**, paste the contents of `client_secret_*.json` (or enter `Client ID` and `Client Secret`), click **Sign in with Google (Browser)**, and grant read-only Gmail access.

---

## 2. Build & Run from Source

```bash
cargo build --release
./target/release/gmail-notifier
```

On first launch (when not yet signed in), the **Settings** dialog opens automatically on the **Account** tab so you can choose **App Password** or **OAuth2**. After signing in, click **Save settings** and close Settings — monitoring continues in the Dock and System Tray.

### CLI Options

- `gmail-notifier` — Start the app (minimized in the Dock if already signed in)
- `gmail-notifier --open-gmail` — Open Gmail in the default browser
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
>
> - To display **Dock unread badges**, enable **Dash to Panel** or **Dash to Dock** (or Ubuntu Dock).
> - To display the **System Tray icon**, enable **AppIndicator and KStatusNotifierItem Support**.

## License

MIT — see [LICENSE](LICENSE).
