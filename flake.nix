{
  description = "Omen Space: HP Laptop manager for Linux";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
      in
      {
        packages = {
          omen-space = pkgs.rustPlatform.buildRustPackage {
            pname = "omen-space";
            version = "2.8.1";

            src = ./.;

            cargoLock = {
              lockFile = ./Cargo.lock;
            };

            nativeBuildInputs = with pkgs; [
              pkg-config
            ];

            buildInputs = with pkgs; [
              dbus
              glib
              gtk4
              libadwaita
              systemd # provides libudev for hidapi
            ];

            postPatch = ''
              substituteInPlace src/omen-gui/src/main.rs \
                --replace-fail '"/usr/share/omen-space/assets"' "\"$out/share/omen-space/assets\""
              substituteInPlace src/omen-gui/src/asset_resolver.rs \
                --replace-fail '"/usr/share/omen-space/assets/{}"' "\"$out/share/omen-space/assets/{}\""
              substituteInPlace src/omen-tray/src/main.rs \
                --replace-fail '"/usr/share/omen-space/assets"' "\"$out/share/omen-space/assets\""
            '';

            buildPhase = ''
              for crate in omen-space-daemon omen-cli omen-tray omen-gui omen-overlay; do
                cargo build --release --manifest-path src/$crate/Cargo.toml
              done
            '';

            installPhase = ''
              mkdir -p $out/libexec/omen-space
              mkdir -p $out/bin
              mkdir -p $out/lib/systemd/system
              mkdir -p $out/lib/sysusers.d
              mkdir -p $out/lib/udev/rules.d
              mkdir -p $out/share/dbus-1/system.d
              mkdir -p $out/share/dbus-1/system-services
              mkdir -p $out/share/dbus-1/services
              mkdir -p $out/share/applications
              mkdir -p $out/share/pixmaps
              mkdir -p $out/share/omen-space/assets

              cp target/*/release/omen-space-daemon $out/libexec/omen-space/omen-space-daemon || cp target/release/omen-space-daemon $out/libexec/omen-space/omen-space-daemon
              cp target/*/release/omen-cli $out/bin/ || cp target/release/omen-cli $out/bin/
              cp target/*/release/omen-tray $out/bin/ || cp target/release/omen-tray $out/bin/
              cp target/*/release/omen-gui $out/bin/ || cp target/release/omen-gui $out/bin/
              cp target/*/release/omen-overlay $out/bin/ || cp target/release/omen-overlay $out/bin/

              cp data/omen-space-daemon.service $out/lib/systemd/system/
              cp data/sysusers.d/omen-space.conf $out/lib/sysusers.d/
              cp data/99-omen-space.rules $out/lib/udev/rules.d/
              cp data/org.hp.omen.conf $out/share/dbus-1/system.d/
              mkdir -p $out/share/polkit-1/actions
              cp data/org.hp.omen.policy $out/share/polkit-1/actions/
              cp data/org.hp.omen.service $out/share/dbus-1/system-services/
              cp data/org.hp.OmenSpace.desktop $out/share/applications/
              cp data/org.hp.OmenSpace.service $out/share/dbus-1/services/
              cp src/omen-gui/assets/omenspace.png $out/share/pixmaps/
              cp -r src/omen-gui/assets/* $out/share/omen-space/assets/

              # Fix systemd paths
              find $out/lib/systemd/system -type f -exec sed -i "s|/usr/libexec|$out/libexec|g" {} +

              # Fix D-Bus system-service paths
              substituteInPlace $out/share/dbus-1/system-services/org.hp.omen.service \
                --replace-fail "/usr/libexec/omen-space/omen-space-daemon" "$out/libexec/omen-space/omen-space-daemon"

              substituteInPlace $out/lib/systemd/system/omen-space-daemon.service \
                --replace-fail "ExecStartPre=/bin/sleep 2" "ExecStartPre=${pkgs.coreutils}/bin/sleep 2" \
                --replace-fail "ReadWritePaths=/sys /etc/omen-space" "ReadWritePaths=/sys -/etc/omen-space"

              # Fix udev rules paths for NixOS
              substituteInPlace $out/lib/udev/rules.d/99-omen-space.rules \
                --replace-fail "/usr/bin/chmod" "${pkgs.coreutils}/bin/chmod" \
                --replace-fail "/usr/bin/chgrp" "${pkgs.coreutils}/bin/chgrp" \
                --replace-fail "/usr/bin/sh" "${pkgs.bash}/bin/sh" \
                --replace-fail "&& chgrp " "&& ${pkgs.coreutils}/bin/chgrp " \
                --replace-fail "&& chmod " "&& ${pkgs.coreutils}/bin/chmod "

              # Fix D-Bus service paths
              substituteInPlace $out/share/dbus-1/services/org.hp.OmenSpace.service \
                --replace-fail "/usr/bin/omen-gui" "$out/bin/omen-gui"
            '';
          };

          default = self.packages.${system}.omen-space;
        };
      }) // {
      nixosModules.default = { config, lib, pkgs, ... }:
        with lib;
        let
          cfg = config.programs.omen-space;
          system = pkgs.stdenv.hostPlatform.system;
        in {
          options.programs.omen-space = {
            enable = lib.mkEnableOption "Omen Space: HP Laptop manager for Linux";
          };

          config = mkIf cfg.enable {
            environment.systemPackages = [ self.packages.${system}.omen-space ];
            services.dbus.packages = [ self.packages.${system}.omen-space ];
            systemd.packages = [ self.packages.${system}.omen-space ];
            
            systemd.services.omen-space-daemon = {
              wantedBy = [ "multi-user.target" ];

              # Fix #283: ensure powerprofilesctl (and its PPD D-Bus service)
              # is resolvable inside the sandboxed systemd unit on NixOS.
              # Without this the PATH-based discovery silently falls back to
              # sysfs-only mode and desktop status bars lose sync with omen-space.
              path = with pkgs; [
                power-profiles-daemon
                iproute2
                nftables
              ];
            };
            
            users.groups.omen-hw = {};

            boot.kernelModules = [ "hp-wmi" "hp-omen-extra" ];

            boot.extraModulePackages = [
              (config.boot.kernelPackages.callPackage ({ stdenv, lib, kernel }: stdenv.mkDerivation {
                pname = "omen-space-driver";
                version = "2.8.1";
                src = "${self.packages.${system}.omen-space.src}/driver";
                hardeningDisable = [ "pic" ];
                nativeBuildInputs = kernel.moduleBuildDependencies;
                makeFlags = (kernel.makeFlags or []) ++ [
                  "KDIR=${kernel.dev}/lib/modules/${kernel.modDirVersion}/build"
                  "M=$(PWD)"
                  "INSTALL_MOD_PATH=$(out)"
                ];
                installTargets = [ "modules_install" ];
              }) {})
            ];
          };
        };
    };
}
