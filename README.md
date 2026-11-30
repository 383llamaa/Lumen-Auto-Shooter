# left_autoclicker_gui (Windows + Linux)

Left-click auto clicker with an egui GUI.

Modes
- Hold LEFT: spams left clicks; holding RIGHT pauses it
- Only while RIGHT is held: spams left clicks only while RIGHT is down
  (optional: also require LEFT held)

F8 exits. Only left clicks are ever sent (never keys).

## Build
Native (Windows or Linux):      cargo build --release

Windows .exe from Linux/Codespaces:
    sudo apt-get update && sudo apt-get install -y mingw-w64
    rustup target add x86_64-pc-windows-gnu
    cargo build --release --target x86_64-pc-windows-gnu
    -> target/x86_64-pc-windows-gnu/release/left_autoclicker_gui.exe

## Run on Linux (needs a real desktop session, X11 or Wayland)
It reads /dev/input and creates a virtual mouse via /dev/uinput, so it needs permission.
Quick:        sudo -E ./left_autoclicker_gui
No sudo (one-time setup, then log out and back in):
    sudo usermod -aG input $USER
    echo 'KERNEL=="uinput", GROUP="input", MODE="0660"' | sudo tee /etc/udev/rules.d/99-uinput.rules
    sudo modprobe uinput && sudo udevadm control --reload-rules && sudo udevadm trigger
