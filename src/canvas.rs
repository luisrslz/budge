//! Drawing surface of the settings window: Direct2D with the colors and fonts of the system.
//! All coordinates are in units of 1/96 inch, so nothing here has to care about scaling.

use crate::system::Key;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

pub type Color = D2D1_COLOR_F;
pub type Area = D2D_RECT_F;

pub const fn area(left: f32, top: f32, width: f32, height: f32) -> Area {
    Area {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub fn contains(a: &Area, x: f32, y: f32) -> bool {
    x >= a.left && x < a.right && y >= a.top && y < a.bottom
}

const fn rgb(hex: u32) -> Color {
    Color {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}

pub fn faded(color: Color, opacity: f32) -> Color {
    Color {
        a: color.a * opacity,
        ..color
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub background: Color,
    pub panel: Color,
    pub panel_hover: Color,
    pub line: Color,
    pub text: Color,
    pub secondary: Color,
    pub control: Color,
    pub accent: Color,
    pub on_accent: Color,
}

impl Theme {
    pub fn system() -> Self {
        let dark = Key(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .number("AppsUseLightTheme")
            == Some(0);
        // Eight shades from light to dark, four bytes each. Windows uses these two for controls.
        let shade = if dark { 1 } else { 4 };
        let accent = Key(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent")
            .bytes("AccentPalette")
            .and_then(|b| b.get(shade * 4..shade * 4 + 3).map(<[u8]>::to_vec))
            .map(|c| rgb(u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2])));
        if dark {
            Self {
                dark,
                background: rgb(0x202020),
                panel: rgb(0x2b2b2b),
                panel_hover: rgb(0x343434),
                line: rgb(0x3a3a3a),
                text: rgb(0xffffff),
                secondary: rgb(0xababab),
                control: rgb(0x9b9b9b),
                accent: accent.unwrap_or(rgb(0x60cdff)),
                on_accent: rgb(0x000000),
            }
        } else {
            Self {
                dark,
                background: rgb(0xf3f3f3),
                panel: rgb(0xfcfcfc),
                panel_hover: rgb(0xf4f4f4),
                line: rgb(0xe2e2e2),
                text: rgb(0x1a1a1a),
                secondary: rgb(0x5d5d5d),
                control: rgb(0x868686),
                accent: accent.unwrap_or(rgb(0x005fb8)),
                on_accent: rgb(0xffffff),
            }
        }
    }

    pub fn background_colorref(&self) -> u32 {
        let byte = |v: f32| (v * 255.0).round() as u32;
        let c = self.background;
        byte(c.r) | byte(c.g) << 8 | byte(c.b) << 16
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Font {
    Body,
    Strong,
    Small,
    Icon,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

pub struct Canvas {
    hwnd: HWND,
    factory: ID2D1Factory,
    /// Body, strong, small and icon text, in the order of `Font`.
    fonts: [IDWriteTextFormat; 4],
    target: Option<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush)>,
}

impl Canvas {
    pub fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            // The first name exists on Windows 11, the second one on Windows 10.
            let text = pick(&write, [w!("Segoe UI Variable Text"), w!("Segoe UI")])?;
            let icons = pick(&write, [w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")])?;
            let font = |family, weight, size| -> Result<IDWriteTextFormat> {
                let format = write.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                let ellipsis = write.CreateEllipsisTrimmingSign(&format)?;
                format.SetTrimming(&trimming, &ellipsis)?;
                Ok(format)
            };
            let fonts = [
                font(text, DWRITE_FONT_WEIGHT_NORMAL, 14.0)?,
                font(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0)?,
                font(text, DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
                font(icons, DWRITE_FONT_WEIGHT_NORMAL, 10.0)?,
            ];
            Ok(Self {
                hwnd,
                factory,
                fonts,
                target: None,
            })
        }
    }

    fn client_pixels(&self) -> D2D_SIZE_U {
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut client) };
        D2D_SIZE_U {
            width: client.right as u32,
            height: client.bottom as u32,
        }
    }

    /// Adapts to a new size or scaling.
    pub fn resize(&mut self) {
        if let Some((target, _)) = &self.target {
            unsafe {
                let dpi = GetDpiForWindow(self.hwnd) as f32;
                target.SetDpi(dpi, dpi);
                if target.Resize(&self.client_pixels()).is_err() {
                    self.target = None;
                }
            }
        }
    }

    pub fn paint(&mut self, background: Color, draw: impl FnOnce(&Painter)) -> Result<()> {
        unsafe {
            if self.target.is_none() {
                let dpi = GetDpiForWindow(self.hwnd) as f32;
                let target = self.factory.CreateHwndRenderTarget(
                    &D2D1_RENDER_TARGET_PROPERTIES {
                        // Plenty for a few controls, and the content survives standby and
                        // driver restarts. It also keeps the graphics driver out of the process.
                        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                        dpiX: dpi,
                        dpiY: dpi,
                        ..Default::default()
                    },
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd: self.hwnd,
                        pixelSize: self.client_pixels(),
                        ..Default::default()
                    },
                )?;
                target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let brush = target.CreateSolidColorBrush(&background, None)?;
                self.target = Some((target, brush));
            }
            let Some((target, brush)) = &self.target else {
                return Ok(());
            };
            target.BeginDraw();
            target.Clear(Some(&background));
            draw(&Painter {
                target: target.cast()?,
                brush,
                fonts: &self.fonts,
            });
            let result = target.EndDraw(None, None);
            // After an error the next paint starts from scratch.
            if result.is_err() {
                self.target = None;
            }
            result
        }
    }
}

unsafe fn pick(write: &IDWriteFactory, names: [PCWSTR; 2]) -> Result<PCWSTR> {
    unsafe {
        let mut fonts = None;
        write.GetSystemFontCollection(&mut fonts, false)?;
        let (mut index, mut exists) = (0, Default::default());
        if let Some(fonts) = fonts {
            fonts.FindFamilyName(names[0], &mut index, &mut exists)?;
        }
        Ok(if exists.as_bool() { names[0] } else { names[1] })
    }
}

pub struct Painter<'a> {
    target: ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    fonts: &'a [IDWriteTextFormat; 4],
}

impl Painter<'_> {
    pub fn fill(&self, a: Area, radius: f32, color: Color) {
        unsafe {
            self.brush.SetColor(&color);
            self.target
                .FillRoundedRectangle(&rounded(a, radius), self.brush);
        }
    }

    /// The outline lies completely inside of `a`.
    pub fn outline(&self, a: Area, radius: f32, width: f32, color: Color) {
        let half = width / 2.0;
        let inner = Area {
            left: a.left + half,
            top: a.top + half,
            right: a.right - half,
            bottom: a.bottom - half,
        };
        unsafe {
            self.brush.SetColor(&color);
            self.target.DrawRoundedRectangle(
                &rounded(inner, radius - half),
                self.brush,
                width,
                None,
            );
        }
    }

    pub fn circle(&self, x: f32, y: f32, radius: f32, color: Color) {
        let a = area(x - radius, y - radius, radius * 2.0, radius * 2.0);
        self.fill(a, radius, color);
    }

    pub fn text(&self, text: &str, a: Area, font: Font, align: Align, color: Color) {
        self.write(text, a, font, align, color, DWRITE_WORD_WRAPPING_NO_WRAP);
    }

    pub fn paragraph(&self, text: &str, a: Area, font: Font, align: Align, color: Color) {
        self.write(text, a, font, align, color, DWRITE_WORD_WRAPPING_WRAP);
    }

    fn write(
        &self,
        text: &str,
        a: Area,
        font: Font,
        align: Align,
        color: Color,
        wrapping: DWRITE_WORD_WRAPPING,
    ) {
        let format = &self.fonts[font as usize];
        let alignment = match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        unsafe {
            let _ = format.SetTextAlignment(alignment);
            let _ = format.SetWordWrapping(wrapping);
            self.brush.SetColor(&color);
            self.target.DrawText(
                &HSTRING::from(text),
                format,
                &a,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    pub fn clipped(&self, a: Area, draw: impl FnOnce()) {
        unsafe {
            self.target
                .PushAxisAlignedClip(&a, D2D1_ANTIALIAS_MODE_ALIASED);
            draw();
            self.target.PopAxisAlignedClip();
        }
    }
}

fn rounded(rect: Area, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    }
}
