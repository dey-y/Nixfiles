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
    in
    {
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

        buildInputs = with pkgs; [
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

        shellHook = ''
          export XDG_DATA_DIRS="${whiteSurData}:${pkgs.gsettings-desktop-schemas}/share/gsettings-schemas/${pkgs.gsettings-desktop-schemas.name}:${pkgs.gtk4}/share/gsettings-schemas/${pkgs.gtk4.name}:$XDG_DATA_DIRS"
        '';
      };
    };
}
