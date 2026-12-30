# dp100-mcp

[MCP](https://modelcontextprotocol.io) server that lets an AI assistant control a DP100, over stdio.

## Tools

| Tool | Effect |
| -- | -- |
| `get_status` | read the output state, measurements, set points, protections and input |
| `measure` | sample the output for up to 60 s: min/average/max of V, A and W, and energy |
| `configure` | change voltage, current limit, OVP or OCP; the output stays on or off as it was |
| `output_on` | set the voltage and current limit, and switch the output on |
| `output_off` | switch the output off |

`output_on` always takes the voltage and current limit, so that they show in the client's
permission prompt. Every change is read back from the device. The output stays on when the
server stops.

## Build

From the root of the repository (needs `pkg-config` and `libudev` on Linux):

    cargo build --release -p dp100-mcp

## Install with Nix

The flake provides `dp100-mcp` and the command line tool of this repository, as `dp100`:

    nix profile install github:Georges760/open_dp100

Or in a NixOS configuration:

    environment.systemPackages = [
      (builtins.getFlake "github:Georges760/open_dp100").packages.${pkgs.stdenv.hostPlatform.system}.default
    ];

`nix develop` opens a shell with what is needed to build with cargo.

## Access to the device on Linux

The HID device is only accessible to root by default. Add this udev rule, then replug the DP100:

    KERNEL=="hidraw*", ATTRS{idVendor}=="2e3c", ATTRS{idProduct}=="af01", MODE="0666"

## Use with Claude Code

    claude mcp add dp100 -- dp100-mcp

Give the full path (`target/release/dp100-mcp`) if it is not installed. Options go at the end:

- `--max-voltage <V>` and `--max-current <A>`: refuse to switch on, or to set, anything above
- `--device <N>`: which DP100 to control when several are connected (from 0)
