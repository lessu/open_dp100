{
  description = "Command line tool and MCP server for the Alientek DP100 power supply";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "open-dp100";
          version = (nixpkgs.lib.importTOML ./dp100-mcp/Cargo.toml).package.version;
          src = self;
          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = nixpkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.udev ];

          # Named one by one to leave out the `open_dp100` binary (src/main.rs): it is a
          # demo that switches the output on as soon as it is run.
          cargoBuildFlags = [
            "--package=open_dp100"
            "--bin=cli"
            "--package=dp100-mcp"
            "--bin=dp100-mcp"
          ];
          cargoTestFlags = [ "--package=dp100-mcp" ];

          # `cli` is too generic for a PATH; `dp100` is the name its own help uses.
          postInstall = "mv $out/bin/cli $out/bin/dp100";

          meta = {
            description = "Command line tool and MCP server for the Alientek DP100 power supply";
            homepage = "https://github.com/Georges760/open_dp100";
            mainProgram = "dp100-mcp";
          };
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = [
            pkgs.clippy
            pkgs.rustfmt
          ];
        };
      });
    };
}
