// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cspell:ignore Noto fontconfig

use femtovg::TextContext;
use i_slint_common::sharedfontique::HashedBlob;
use i_slint_core::textlayout::sharedparley::parley;
use std::cell::RefCell;
use std::collections::HashMap;

pub struct FontCache {
    pub(crate) text_context: femtovg::TextContext,
    fonts: HashMap<(HashedBlob, u32), femtovg::FontId>,
}

impl Default for FontCache {
    fn default() -> Self {
        let text_context = TextContext::default();
        Self {
            text_context,
            fonts: Default::default(),
        }
    }
}

impl FontCache {
    pub fn font(&mut self, font: &parley::FontData) -> femtovg::FontId {
        let text_context = self.text_context.clone();

        *self
            .fonts
            .entry((font.data.clone().into(), font.index))
            // YQdesk patch: the load goes through the `load_font` wrapper below.
            .or_insert_with(move || load_font(&text_context, font))
    }
}

// YQdesk patch: opt-in timing of font loads, for the startup investigation
// (plan B Task 17). With `YQ_TEXT_TIMING` set, each load is logged to stderr.
fn load_font(text_context: &femtovg::TextContext, font: &parley::FontData) -> femtovg::FontId {
    let started = std::time::Instant::now();
    let id = text_context
        .add_shared_font_with_index(font.data.clone(), font.index)
        .unwrap();
    if text_timing() {
        eprintln!(
            "yq text timing: font load ({} bytes, index {}): {} ms",
            font.data.len(),
            font.index,
            started.elapsed().as_millis()
        );
    }
    id
}

/// YQdesk patch: whether the text renderings are timed (`YQ_TEXT_TIMING`).
pub(crate) fn text_timing() -> bool {
    std::env::var_os("YQ_TEXT_TIMING").is_some_and(|value| !value.is_empty())
}

thread_local! {
    pub static FONT_CACHE: RefCell<FontCache> = RefCell::new(Default::default())
}
