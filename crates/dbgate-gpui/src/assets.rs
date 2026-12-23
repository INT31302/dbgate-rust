use crate::backend::EngineKind;
use gpui::{Image, ImageFormat, Img, ObjectFit, Styled, StyledImage, img, px};
use std::sync::{Arc, OnceLock};

const LOGO_PNG: &[u8] = include_bytes!("../../../assets/logo.png");
const POSTGRES_SVG: &[u8] = include_bytes!("../../../assets/postgres.svg");
const REDIS_SVG: &[u8] = include_bytes!("../../../assets/redis.svg");

pub fn app_logo_image() -> Arc<Image> {
    static CACHE: OnceLock<Arc<Image>> = OnceLock::new();
    CACHE
        .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, LOGO_PNG.to_vec())))
        .clone()
}

pub fn postgres_icon_image() -> Arc<Image> {
    static CACHE: OnceLock<Arc<Image>> = OnceLock::new();
    CACHE
        .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Svg, POSTGRES_SVG.to_vec())))
        .clone()
}

pub fn redis_icon_image() -> Arc<Image> {
    static CACHE: OnceLock<Arc<Image>> = OnceLock::new();
    CACHE
        .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Svg, REDIS_SVG.to_vec())))
        .clone()
}

pub fn engine_icon_image(engine: EngineKind) -> Arc<Image> {
    match engine {
        EngineKind::Postgres => postgres_icon_image(),
        EngineKind::Redis => redis_icon_image(),
    }
}

pub fn brand_logo(size_px: f32) -> Img {
    img(app_logo_image())
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .object_fit(ObjectFit::Contain)
}

pub fn engine_icon(engine: EngineKind, size_px: f32) -> Img {
    img(engine_icon_image(engine))
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .object_fit(ObjectFit::Contain)
}
