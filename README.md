# Monitor Inputs for Ballista

**Plugin version:** 2.0.0 (test build) · **Ballista:** for 0.6.0

Switch monitor inputs from a Stream Deck. A **Monitors** button opens a page
with one column per detected monitor: maker, location and current input on top,
**Next** input below it. Next wraps around, so it reaches every input. Back is
in the top left, with **Rescan** below it.

![The Monitors page on a Stream Deck XL](docs/monitors-page.png)

Each monitor is named after its place in your display settings:

![Monitor layouts and the keys they produce](docs/locations.png)

*The keys in both pictures are drawn by the plugin itself with example
monitors. They are not photos, and Ballista's Back key may look different.*

## Tested on

- **With real monitors:** a Stream Deck XL, KDE Plasma on Wayland, and three
  monitors (2x Acer KA242Y, 1x KTC H32S17).
  - Version 2.0.0 (rewritten in Rust): first-press setup, monitor detection,
    the page and Back tested on Ballista 0.6.0. Switching inputs has only been
    tested with simulated monitors since the rewrite.
  - Version 1.6.2 (Python): tested on Ballista 0.6.0, including Next, Rescan
    and Back.
- **Monitor locations only, with virtual screens, on 1.x:** GNOME 51, Sway and labwc on
  Wayland; XFCE, Cinnamon, MATE and LXQt on X11. Input switching still needs
  testing there.

> **Hyprland is not supported in this test build.** It has not been tested, so
> monitor locations and input switching may not work. You can try it at your
> own risk, but it is not part of this round of testing.

## You need

- 64-bit PC Linux (x86_64) with Ballista 0.3.0 or newer (tested on 0.5.2 and
  0.6.0 only)
- A Stream Deck with keys and screens (not the Pedal). Back uses the first
  column, so a Mini fits 2 monitors, a + or Neo 3, an MK.2 or Original 4, and
  an XL 7
- `ddcutil`
  - Arch: `sudo pacman -S ddcutil`
  - Debian/Ubuntu: `sudo apt install ddcutil`
  - Fedora: `sudo dnf install ddcutil`
- On X11 desktops only: `xrandr` (Arch: `xorg-xrandr`, Debian/Ubuntu:
  `x11-xserver-utils`, Fedora: `xrandr`)
- DDC/CI turned on in each monitor's own menu
- Access to `/dev/i2c-*`. If `ddcutil detect` only works with sudo:
  `sudo modprobe i2c-dev`, then `sudo usermod -aG i2c $USER`, then log out and
  back in. (If there is no `i2c` group, see ddcutil's own documentation.)

## Install

1. Download the zip from the
   [latest release](https://github.com/Mattdubs9699/MonitorInputs/releases). In
   Ballista's store, choose **Install Local > Install from ZIP** and pick it.
2. Drag **Monitors** onto any free key.
3. Press that key on the deck once. Ballista closes and comes back by itself
   within a few seconds, and the key is now a folder.
4. Press it again to open it. Back, the monitors and their inputs are already
   in place. There is nothing to add inside the folder.

The restart is needed because Ballista only reads its profiles when it starts.
Your profile is backed up first, next to `profiles.json`.

If the key says **First close** and an app's name, that app was started from
the deck and would be closed by the restart. Close it and press again.

If something doesn't work, check the requirements:

    ~/.local/share/ballista/plugins/com_mattdubs9699_MonitorInputs/bin/linux-x86_64/monitor-inputs --check

**Updating?** Install the new zip over the old version. Don't uninstall first,
as that deletes the plugin's settings. Folders made by older versions keep
working, but only new ones have a black background on every key (and, before
1.6.0, a Rescan key). To get that, delete the folder key, drag **Monitors** on
again and press it. Version 2 no longer needs Python or Pillow.

## Good to know

- **Switching to an empty input** makes the screen go black for a few seconds.
  Many monitors then jump back by themselves. Keep the monitor's own buttons
  handy the first time.
- **A `?` after the input** means the monitor doesn't report its input, so the
  plugin shows the last one it asked for. It can be wrong.
- **After plugging in, unplugging or rearranging monitors,** press **Rescan**.
  Opening the page also rescans.
- **A greyed-out monitor** has stopped answering, sometimes because it is
  showing another input. Try **Next** to bring it back. **Rescan** removes it
  if it is no longer connected.
- **To skip inputs you don't use**, create
  `~/.local/share/ballista/plugin_data/com_mattdubs9699_MonitorInputs/inputs_in_use.json`
  and press **Rescan**:

      {"Acer KA242Y": ["HDMI-1"], "KTC H32S17": ["DisplayPort-1", "HDMI-1"]}

  Use the maker and model as shown in the plugin's log (see below). `ddcutil capabilities`
  lists the input names under "Feature: 60".
- **Location** (Left, Center, Top, Bottom Right...) comes from your desktop's
  display settings, including stacked, pyramid and grid layouts. After
  rearranging screens there, press **Rescan**. Columns run top to bottom, then
  left to right. It works on Wayland desktops and, through `xrandr`, on X11
  ones. If no location is found, the connector (such as HDMI-A-1) is shown.

## Remove

Delete the Monitors key in Ballista, then uninstall the plugin there.

## Reporting a problem

Open an [issue](https://github.com/Mattdubs9699/MonitorInputs/issues). Useful
to include: monitor models, desktop, the output of the `--check`
command above, and the plugin's log lines:

    grep "MonitorInputs\]" ~/.local/share/ballista/logs/ballista.log | tail -40

## Building

    rustup target add x86_64-unknown-linux-musl
    cargo test
    ./build-package.sh

The zip ends up in `dist/`.

## License

MIT. Included libraries and the Noto Sans font have their own licenses, listed
in [THIRD-PARTY.txt](THIRD-PARTY.txt).
