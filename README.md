# Monitor Inputs for Ballista

**Plugin version:** 2.1.2 · **Ballista:** for 0.6.0

Switch monitor inputs from a Stream Deck. Each **Switch Input** key shows one
monitor: its maker, location and current input. Press it to switch that monitor
to its next input. Only inputs that showed a picture at the last **Rescan** are
used.

![Three Switch Input keys on a six-key deck](docs/keys.png)

Each monitor is named after its place in your display settings:

![Monitor layouts and the keys they produce](docs/locations.png)

*The keys in both pictures are drawn by the plugin itself with example
monitors. They are not photos.*

## Tested on

- **Version 2.1.0, with real devices:** a Stream Deck XL, Ballista 0.6.0, KDE
  Plasma on Wayland, and three monitors (2x Acer KA242Y, 1x KTC H32S17). Rescan
  found a Nintendo Switch 2 on the KTC, and the key switched from the PC to it
  and back.
- **Version 2.1.1, finding the monitor only:** Linux Mint with ddcutil 1.4.1 and a
  Lenovo T2324pA.
- **Monitor locations only, with virtual screens, on 1.x:** GNOME 51, Sway and labwc on
  Wayland; XFCE, Cinnamon, MATE and LXQt on X11. Input switching still needs
  testing there.

> **Hyprland is not supported yet.** It has not been tested, so
> monitor locations and input switching may not work. You can try it at your
> own risk.

## You need

- 64-bit PC Linux (x86_64) with Ballista 0.3.0 or newer (tested on 0.5.2 and
  0.6.0 only)
- A Stream Deck with keys and screens (not the Pedal)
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
2. Drag **Switch Input** onto a free key, once for each monitor.

A new key takes the first monitor that has no key on that page yet, and keeps it.
To choose another, select the key in Ballista and pick a **Monitor** in its
Action Settings.

3. Turn on and wake your other devices, leave Auto Input on in each monitor's own
   menu, and press **Rescan** in a key's Action Settings. The plugin tries every
   input and keeps the ones with a picture. Screens go dark for up to a minute.

If something doesn't work, check the requirements:

    ~/.local/share/ballista/plugins/com_mattdubs9699_MonitorInputs/bin/linux-x86_64/monitor-inputs --check

**Updating from 2.0.0 or older?** Install the new zip over the old version. Don't
uninstall first, as that deletes the plugin's settings. The old **Monitors**
folder no longer works: delete it and add **Switch Input** keys instead. The
plugin no longer restarts Ballista or changes your profile.

## Good to know

- **Switching to an empty input** makes the screen go black for a few seconds.
  Many monitors then jump back by themselves. Keep the monitor's own buttons
  handy the first time.
- **If a monitor jumps back to the PC after a few seconds,** it found no picture
  on that input. Check that the other device is awake and its cable carries video.
- **Leave Auto Input (or Auto Source) on** in the monitor's own menu if you can.
  With it off, some monitors (such as the KTC H32S17) fall asleep on an input
  without a picture and then ignore the PC. Use the monitor's own buttons to
  bring it back.
- **A `?` after the input** means the monitor doesn't report its input, so the
  plugin shows the last one it asked for. It can be wrong.
- **After connecting another device or rearranging monitors,** press **Rescan**
  again. A device that is off or asleep is not found. Some monitors never tell
  which input they show; there, finding inputs may not work.
- **A greyed-out monitor** has stopped answering, sometimes because it is
  showing another input. Press the key to try to bring it back.
- **"Not connected"** means the chosen monitor is gone, or that there are more
  keys than monitors.
- **To skip inputs you don't use**, create
  `~/.local/share/ballista/plugin_data/com_mattdubs9699_MonitorInputs/inputs_in_use.json`
  and press **Rescan**:

      {"Acer KA242Y": ["HDMI-1"], "KTC H32S17": ["DisplayPort-1", "HDMI-1"]}

  Use the maker and model as shown in the plugin's log (see below). `ddcutil capabilities`
  lists the input names under "Feature: 60".
- **Location** (Left, Center, Top, Bottom Right...) comes from your desktop's
  display settings, including stacked, pyramid and grid layouts. After
  rearranging screens there, press **Rescan**. Monitors are ordered top to
  bottom, then left to right. It works on Wayland desktops and, through `xrandr`, on X11
  ones. If no location is found, the connector (such as HDMI-A-1) is shown, or the
  monitor's bus (such as i2c-4) if `ddcutil` cannot tell the connector.

## Remove

Delete the Switch Input keys in Ballista, then uninstall the plugin there.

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
