{
  description = "Nixfile — Gestor de archivos y selector 2-en-1 en Rust + GTK4 + CSS para NixOS/Hyprland";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      whiteSurData = "${pkgs.whitesur-icon-theme}/share";
      gstPluginPath = pkgs.lib.makeSearchPath "lib/gstreamer-1.0" [
        pkgs.gst_all_1.gst-plugins-base
        pkgs.gst_all_1.gst-plugins-good
        pkgs.gst_all_1.gst-plugins-bad
        pkgs.gst_all_1.gst-libav
      ];
      gdkPixbufModuleFile = "${pkgs.gdk-pixbuf}/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache";
      runtimeDeps = with pkgs; [
        gtk4
        vte-gtk4
        glib
        cairo
        pango
        gdk-pixbuf
        graphene
        harfbuzz
        librsvg
        whitesur-icon-theme
        ffmpegthumbnailer
        gst_all_1.gstreamer
        gst_all_1.gst-plugins-base
        gst_all_1.gst-plugins-good
        gst_all_1.gst-plugins-bad
        gst_all_1.gst-libav
      ];
    in
    {
      packages.${system}.default = pkgs.rustPlatform.buildRustPackage {
        pname = "nixfile";
        version = "0.1.0";
        src = self;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          wrapGAppsHook4
        ];

        buildInputs = runtimeDeps;

        preFixup = ''
          gappsWrapperArgs+=(
            --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.ffmpegthumbnailer ]}"
            --prefix GST_PLUGIN_SYSTEM_PATH_1_0 : "${gstPluginPath}"
            --set GDK_PIXBUF_MODULE_FILE "${gdkPixbufModuleFile}"
            --prefix XDG_DATA_DIRS : "${whiteSurData}"
          )
        '';

        postInstall = ''
          install -Dm644 nixfile.desktop $out/share/applications/nixfile.desktop
          install -Dm644 assets/icon.png $out/share/icons/hicolor/512x512/apps/nixfile.png
          install -Dm644 assets/icons/256x256.png $out/share/icons/hicolor/256x256/apps/nixfile.png
          install -Dm644 assets/icons/128x128.png $out/share/icons/hicolor/128x128/apps/nixfile.png
          install -Dm644 assets/icons/32x32.png $out/share/icons/hicolor/32x32/apps/nixfile.png
          install -Dm755 scripts/portal-wrapper.sh $out/libexec/nixfile/portal-wrapper.sh
        '';

        meta = with pkgs.lib; {
          description = "Gestor de archivos y selector 2-en-1 en Rust + GTK4 + CSS para NixOS/Hyprland";
          license = licenses.mit;
          mainProgram = "nixfile";
          platforms = platforms.linux;
        };
      };

      devShells.${system}.default = pkgs.mkShell {
        name = "nixfile-dev";

        GST_PLUGIN_SYSTEM_PATH_1_0 = gstPluginPath;
        GDK_PIXBUF_MODULE_FILE = gdkPixbufModuleFile;

        nativeBuildInputs = with pkgs; [
          rustc
          cargo
          rustfmt
          clippy
          rust-analyzer
          pkg-config
          wrapGAppsHook4
        ];

        buildInputs = runtimeDeps;

        shellHook = ''
          export XDG_DATA_DIRS="${whiteSurData}:${pkgs.gsettings-desktop-schemas}/share/gsettings-schemas/${pkgs.gsettings-desktop-schemas.name}:${pkgs.gtk4}/share/gsettings-schemas/${pkgs.gtk4.name}:$XDG_DATA_DIRS"
        '';
      };
    };
}
