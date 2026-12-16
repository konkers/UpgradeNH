use gpui::{Rgba, rgb, rgba};

/// Zed / `shadcn/ui`-inspired Zinc color tokens with distinct selection accents and Dark/Light parity.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub bg: Rgba,
    pub surface: Rgba,
    pub card: Rgba,
    pub card_hover: Rgba,
    pub border: Rgba,
    pub border_hover: Rgba,
    pub fg: Rgba,
    pub muted: Rgba,
    pub primary_bg: Rgba,
    pub primary_hover: Rgba,
    pub primary_fg: Rgba,
    pub accent_fg: Rgba,
    pub accent_border: Rgba,
    pub accent_tint: Rgba,
    pub accent_tint_hover: Rgba,
    pub success_fg: Rgba,
    pub success_solid: Rgba,
    pub success_border: Rgba,
    pub success_tint: Rgba,
    pub success_tint_hover: Rgba,
    pub warn_fg: Rgba,
    pub warn_tint: Rgba,
    pub danger_fg: Rgba,
    pub danger_tint: Rgba,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg: rgb(0x09090b),
            surface: rgb(0x111115),
            card: rgb(0x16161c),
            card_hover: rgb(0x20202a),
            border: rgb(0x27272a),
            border_hover: rgb(0x52525b),
            fg: rgb(0xfafafa),
            muted: rgb(0xa1a1aa),
            primary_bg: rgb(0x3b82f6),
            primary_hover: rgb(0x2563eb),
            primary_fg: rgb(0xffffff),
            accent_fg: rgb(0x60a5fa),
            accent_border: rgb(0x3b82f6),
            accent_tint: rgba(0x3b82f624),
            accent_tint_hover: rgba(0x3b82f63a),
            success_fg: rgb(0x34d399),
            success_solid: rgb(0x10b981),
            success_border: rgb(0x10b981),
            success_tint: rgba(0x10b9812e),
            success_tint_hover: rgba(0x10b98142),
            warn_fg: rgb(0xfbbf24),
            warn_tint: rgba(0xf59e0b24),
            danger_fg: rgb(0xf87171),
            danger_tint: rgba(0xef444424),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg: rgb(0xffffff),
            surface: rgb(0xf4f4f5),
            card: rgb(0xffffff),
            card_hover: rgb(0xf4f4f5),
            border: rgb(0xe4e4e7),
            border_hover: rgb(0xa1a1aa),
            fg: rgb(0x09090b),
            muted: rgb(0x71717a),
            primary_bg: rgb(0x2563eb),
            primary_hover: rgb(0x1d4ed8),
            primary_fg: rgb(0xffffff),
            accent_fg: rgb(0x1d4ed8),
            accent_border: rgb(0x2563eb),
            accent_tint: rgba(0x2563eb18),
            accent_tint_hover: rgba(0x2563eb28),
            success_fg: rgb(0x047857),
            success_solid: rgb(0x059669),
            success_border: rgb(0x059669),
            success_tint: rgba(0x10b98122),
            success_tint_hover: rgba(0x10b98132),
            warn_fg: rgb(0xb45309),
            warn_tint: rgba(0xf59e0b22),
            danger_fg: rgb(0xb91c1c),
            danger_tint: rgba(0xef444422),
        }
    }
}
