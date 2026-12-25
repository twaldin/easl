//! Elsewhere than on Linux, GPUI has no renderer that draws without a window and that this app can use.

use gpui::{App, Context, Entity, Platform, Render, Result, Window};
use image::RgbaImage;
use std::{convert::Infallible, marker::PhantomData, time::Instant};

pub(crate) const DRAWS: bool = false;

pub(crate) fn share(_: &dyn Platform) {}

pub(crate) struct Offscreen<V>(Infallible, PhantomData<V>);

impl<V: Render> Offscreen<V> {
    pub(crate) fn new(_: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static) -> Result<Self> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
    }

    pub(crate) fn update<R>(&self, _: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R) -> R {
        match self.0 {}
    }

    pub(crate) fn resize(&self, _: [f64; 2], _: f32) {
        match self.0 {}
    }

    pub(crate) fn frame(&self, _: Option<[u32; 2]>) -> Option<Result<RgbaImage>> {
        match self.0 {}
    }

    pub(crate) fn turn(&self, _: Instant) -> bool {
        match self.0 {}
    }
}
