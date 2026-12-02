# Installation & First Launch

Pre-built desktop installers are published on the [**GitHub Releases page**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest) for Windows, macOS (Apple Silicon & Intel), and Linux—no Rust or Node.js toolchain required.

---

## 1. Download & Install Pre-Built Desktop App

=== "macOS (Apple Silicon & Intel)"

    | Architecture | Direct Download |
    | :--- | :--- |
    | **Apple Silicon (M1–M4)** | [**⬇ Download `RSS-DecisionRanking4Science_macOS_AppleSilicon.dmg`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_macOS_AppleSilicon.dmg) |
    | **Intel (x86_64)** | [**⬇ Download `RSS-DecisionRanking4Science_macOS_Intel.dmg`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_macOS_Intel.dmg) |

    !!! important "macOS First-Launch Note (Gatekeeper / `xattr`)"
        Alpha builds are not notarized with a paid Apple Developer certificate yet, so macOS Gatekeeper may block first launch or display *"RSS-DecisionRanking4Science is damaged and can't be opened"*.

        1. Open the `.dmg` and drag **`RSS-DecisionRanking4Science.app`** into **`/Applications`**.
        2. Run once in **Terminal** to clear the quarantine attribute:
           ```bash
           xattr -cr /Applications/RSS-DecisionRanking4Science.app
           ```
        3. Launch **RSS-DecisionRanking4Science** normally from **Applications**.

=== "Linux (Ubuntu, Debian, Fedora & AppImage)"

    | Format | Target Distros | Direct Download |
    | :--- | :--- | :--- |
    | **`.deb`** | Ubuntu / Debian / Mint / Pop!_OS | [**⬇ Download `RSS-DecisionRanking4Science_Linux_amd64.deb`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Linux_amd64.deb) |
    | **`.rpm`** | Fedora / RHEL / openSUSE | [**⬇ Download `RSS-DecisionRanking4Science_Linux_x86_64.rpm`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Linux_x86_64.rpm) |
    | **`.AppImage`** | Universal Linux (x86_64) | [**⬇ Download `RSS-DecisionRanking4Science_Linux_amd64.AppImage`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Linux_amd64.AppImage) |

    ```bash
    # Ubuntu / Debian
    sudo apt install ./RSS-DecisionRanking4Science_Linux_amd64.deb

    # Fedora / RHEL
    sudo dnf install ./RSS-DecisionRanking4Science_Linux_x86_64.rpm

    # Universal AppImage
    chmod +x RSS-DecisionRanking4Science_Linux_amd64.AppImage
    ./RSS-DecisionRanking4Science_Linux_amd64.AppImage
    ```

=== "Windows (x64)"

    | Format | Direct Download |
    | :--- | :--- |
    | **NSIS Setup (`.exe`)** | [**⬇ Download `RSS-DecisionRanking4Science_Windows_x64-setup.exe`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Windows_x64-setup.exe) |
    | **MSI Installer (`.msi`)** | [**⬇ Download `RSS-DecisionRanking4Science_Windows_x64.msi`**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Windows_x64.msi) |

    !!! note "Windows SmartScreen on First Launch"
        Because alpha installers are not code-signed yet, if Windows Defender SmartScreen appears, click **More info** → **Run anyway**.

---

## 2. Where Your Data & AI Skills Live

On first launch, **RSS-DecisionRanking4Science** automatically creates a single self-contained folder inside your home directory (assuming username `janedoe`):

| Operating System | Default Data & AI Skills Folder | SQLite Database |
| :--- | :--- | :--- |
| **Linux** | `/home/janedoe/RSS-DecisionRanking4Science` | `/home/janedoe/RSS-DecisionRanking4Science/rss_ranking.db` |
| **macOS** | `/Users/janedoe/RSS-DecisionRanking4Science` | `/Users/janedoe/RSS-DecisionRanking4Science/rss_ranking.db` |
| **Windows** | `C:\Users\janedoe\RSS-DecisionRanking4Science` | `C:\Users\janedoe\RSS-DecisionRanking4Science\rss_ranking.db` |

You can inspect, open, or move this folder at any time via **🤖 AI Skills & Info → Change Folder...** (or **Settings → Data & AI Skills Folder**); existing `rss_ranking.db` and `secrets.enc` files are copied across automatically when switching folders.

---

## 3. Building from Source (Optional)

If you prefer compiling from source (desktop GUI or headless CLI):

=== "Linux Prerequisites"

    ```bash
    # Ubuntu / Debian
    sudo apt-get update && sudo apt-get install -y \
      build-essential pkg-config libssl-dev libwebkit2gtk-4.1-dev \
      libappindicator3-dev librsvg2-dev patchelf xdg-utils

    # Fedora
    sudo dnf install -y \
      gcc pkgconf-pkg-config openssl-devel webkit2gtk4.1-devel \
      libappindicator-gtk3-devel librsvg2-devel patchelf xdg-utils
    ```

=== "macOS & Windows Prerequisites"

    - **macOS**: Xcode Command Line Tools (`xcode-select --install`) + Rust stable (`rustup`).
    - **Windows**: Microsoft C++ Build Tools + WebView2 Runtime (pre-installed on Windows 10/11) + Rust stable (`rustup`).

Then clone and run:

```bash
git clone https://github.com/dylanfesta/RSS-DecisionRanking4Science.git
cd RSS-DecisionRanking4Science

# Launch the Tauri desktop app
cargo run --manifest-path src-tauri/Cargo.toml

# Or build a lightweight headless CLI binary (no WebKitGTK/GUI dependencies needed!)
cargo build --release --manifest-path src-tauri/Cargo.toml --no-default-features
./src-tauri/target/release/rss-decisionranking4science feeds list
```

Continue to **[First 5 Minutes](getting-started.md)** to set up your first feeds and ranking rules!
