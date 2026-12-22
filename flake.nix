{
  description = "The tools rmx is built, tested and released with; `nix develop` has them all";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      # What each system makes releases for.
      linux = [
        "x86_64-unknown-linux-gnu"
        "aarch64-unknown-linux-gnu"
        "x86_64-unknown-linux-musl"
        "aarch64-unknown-linux-musl"
      ];
      darwin = [
        "x86_64-apple-darwin"
        "aarch64-apple-darwin"
      ];
      systems = {
        x86_64-linux = linux;
        aarch64-linux = linux;
        aarch64-darwin = darwin;
      };
      shell =
        system: targets:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          # The latest which `flake.lock` knows of.
          rust = (rust-overlay.lib.mkRustBin { } pkgs).stable.latest.minimal.override {
            inherit targets;
            extensions = [
              "clippy"
              "rust-analyzer"
              "rust-src"
              "rustfmt"
            ];
          };
        in
        pkgs.mkShell {
          packages = [
            rust
            pkgs.cargo-fuzz
            pkgs.cargo-zigbuild
            pkgs.zig_0_17 # libghostty-vt
          ];
          # Zig looks for the SDK with xcrun, and has to find the system's
          # rather than the one Nix has in its place.
          shellHook = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
            unset SDKROOT DEVELOPER_DIR
            export PATH=$(echo "$PATH" | tr ':' '\n' | grep -v xcbuild | tr '\n' ':')
          '';
        };
    in
    {
      devShells = builtins.mapAttrs (system: targets: {
        default = shell system targets;
      }) systems;
    };
}
