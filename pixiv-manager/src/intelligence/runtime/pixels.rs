use super::Pack;
use fast_image_resize::{
    images::{Image, ImageRef},
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
};
use image::DynamicImage;
use std::borrow::Cow;

struct Transform {
    side: usize,
    padding: Option<u8>,
    filter: FilterType,
    mean: [f32; 3],
    std: [f32; 3],
}

impl Transform {
    fn for_pack(pack: Pack) -> Result<Self, String> {
        Ok(match pack {
            Pack::Haruka => Self {
                side: 448,
                padding: Some(255),
                filter: FilterType::CatmullRom,
                mean: [0.485, 0.456, 0.406],
                std: [0.229, 0.224, 0.225],
            },
            Pack::Pixai | Pack::Compact | Pack::Base | Pack::Large => Self {
                side: match pack {
                    Pack::Pixai => 1008,
                    Pack::Compact | Pack::Base => 224,
                    _ => 384,
                },
                padding: (pack == Pack::Pixai).then_some(0),
                filter: FilterType::Bilinear,
                mean: [0.5; 3],
                std: [0.5; 3],
            },
            Pack::Ccip => Self {
                side: 384,
                padding: None,
                filter: FilterType::Bilinear,
                mean: [0.48145466, 0.4578275, 0.40821073],
                std: [0.26862954, 0.261_302_6, 0.275_777_1],
            },
            _ => return Err(format!("{pack:?} is not an image model")),
        })
    }
}

// Flatten alpha against white *before* resampling. PixAI's black letterbox
// is independent of the background of the picture itself.
fn rgb(image: &DynamicImage) -> Cow<'_, [u8]> {
    if let Some(rgb) = image.as_rgb8() {
        return Cow::Borrowed(rgb.as_raw());
    }
    if !image.color().has_alpha() {
        return Cow::Owned(image.to_rgb8().into_raw());
    }
    let converted;
    let rgba = if let Some(rgba) = image.as_rgba8() {
        rgba
    } else {
        converted = image.to_rgba8();
        &converted
    };
    let mut bytes = Vec::with_capacity(rgba.as_raw().len() / 4 * 3);
    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        bytes.extend([r, g, b].map(|c| 255 - (((255 - c as u16) * a as u16 + 127) / 255) as u8));
    }
    Cow::Owned(bytes)
}

#[derive(Default)]
pub(super) struct Pixels {
    resized: Vec<u8>,
    pub(super) channels: Vec<f32>,
}

impl Pixels {
    pub(super) fn prepare(
        &mut self,
        pack: Pack,
        image: &DynamicImage,
    ) -> Result<[usize; 4], String> {
        let transform = Transform::for_pack(pack)?;
        let side = transform.side;
        let (width, height) = (image.width(), image.height());
        if width == 0 || height == 0 {
            return Err("Cannot analyze an empty image".into());
        }
        let (w, h) = if transform.padding.is_some() {
            let long = u64::from(width.max(height));
            let fit = |n| ((u64::from(n) * side as u64 / long) as usize).max(1);
            (fit(width), fit(height))
        } else {
            (side, side)
        };
        let rgb = rgb(image);
        let data = if (width as usize, height as usize) == (w, h) {
            &*rgb
        } else {
            let src =
                ImageRef::new(width, height, &rgb, PixelType::U8x3).map_err(|e| e.to_string())?;
            self.resized.resize(w * h * 3, 0);
            let mut dst =
                Image::from_slice_u8(w as u32, h as u32, &mut self.resized, PixelType::U8x3)
                    .map_err(|e| e.to_string())?;
            let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(transform.filter));
            Resizer::new()
                .resize(&src, &mut dst, &options)
                .map_err(|e| e.to_string())?;
            &self.resized
        };
        let left = (side - w) / 2;
        let top = (side - h) / 2;
        self.channels.resize(3 * side * side, 0.0);
        for (c, plane) in self.channels.chunks_exact_mut(side * side).enumerate() {
            let normalize = |v: u8| (f32::from(v) / 255.0 - transform.mean[c]) / transform.std[c];
            if let Some(padding) = transform.padding {
                if w != side || h != side {
                    plane.fill(normalize(padding));
                }
            }
            for (source, row) in data
                .chunks_exact(w * 3)
                .zip(plane.chunks_exact_mut(side).skip(top))
            {
                for (pixel, value) in source.chunks_exact(3).zip(&mut row[left..]) {
                    *value = normalize(pixel[c]);
                }
            }
        }
        Ok([1, 3, side, side])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    #[test]
    fn transparent_pixels_are_white_inside_black_letterbox() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(2, 1, Rgba([40, 0, 130, 0])));
        let mut pixels = Pixels::default();
        assert_eq!(
            pixels.prepare(Pack::Pixai, &image).unwrap(),
            [1, 3, 1008, 1008]
        );
        for plane in pixels.channels.chunks_exact(1008 * 1008) {
            assert_eq!(plane[251 * 1008], -1.0);
            assert_eq!(plane[252 * 1008], 1.0);
            assert_eq!(plane[756 * 1008], -1.0);
        }
    }

    #[test]
    fn letterbox_and_stretch_have_different_geometry_and_rgb_statistics() {
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(1, 2, Rgb([255, 0, 128])));
        let mut pixels = Pixels::default();
        pixels.prepare(Pack::Haruka, &image).unwrap();
        let green = &pixels.channels[448 * 448..];
        assert!((green[111] - 0.544 / 0.224).abs() < 1e-5);
        assert!((green[112] + 0.456 / 0.224).abs() < 1e-5);
        assert_eq!(
            pixels.prepare(Pack::Base, &image).unwrap(),
            [1, 3, 224, 224]
        );
        let area = 224 * 224;
        assert_eq!(pixels.channels[0], 1.);
        assert_eq!(pixels.channels[area], -1.);
        assert!((pixels.channels[2 * area] - 1. / 255.).abs() < 1e-6);
        pixels.prepare(Pack::Ccip, &image).unwrap();
        assert!((pixels.channels[0] - 0.51854534 / 0.26862954).abs() < 1e-5);
    }
}
