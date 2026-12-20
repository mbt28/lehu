// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
/// The text's sizes at the screens' larger factors (`lehu_ui::SCALES`,
/// 1.25 and 1.5) of the sizes they use at 1:1 (16, 20, 28, 40, 56 px):
/// the renderer draws a size it has no glyphs for with the next smaller
/// one it has. 84 (56 at 1.5) is left out: the side panel's distance at
/// 1.5 is drawn at 70, which saves about 0.4 MB.
const SCALED_SIZES: &str = "24,25,30,35,42,50,60,70";

fn main() {
    // Glyphs are rendered at build time for the software renderer, so the
    // board needs no font files and no fontconfig (one with no fonts is
    // fine too: vendor/fontique skips what it cannot match).
    // SAFETY: the build script is one thread; the compiler below reads it.
    unsafe { std::env::set_var("SLINT_FONT_SIZES", SCALED_SIZES) };
    let cfg = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer);
    slint_build::compile_with_config("ui/app.slint", cfg).expect("the screens compile");
}
