//! A4 页面几何、单元格落位与文字编码。
//!
//! 所有长度都是 PDF 用户坐标（pt，1 pt = 1/72 英寸）。A4 = 210 x 297 mm =
//! 595.276 x 841.890 pt，10 mm 边距 = 28.346 pt。
//!
//! 页面自上而下分三段：标题带、二维码网格、页脚带。网格每格的行优先顺序是
//! 「先左后右、先上后下」，即第 0 格在左上角。

/// A4 宽度（pt）。
pub(crate) const PAGE_WIDTH: f32 = 595.276;
/// A4 高度（pt）。
pub(crate) const PAGE_HEIGHT: f32 = 841.890;
/// 页边距 10 mm（pt）。
pub(crate) const PAGE_MARGIN: f32 = 28.346;

/// 顶部标题带高度（pt）。
const TITLE_BAND: f32 = 18.0;
/// 底部页脚带高度（pt）。
const FOOTER_BAND: f32 = 14.0;
/// 每格图像下方给标签预留的高度（6pt 文字 + 上间距）。
const LABEL_BAND: f32 = 9.0;
/// 相邻两格之间的最小留白（pt），既是横向间隔也是纵向间隔。
const CELL_GAP: f32 = 2.0;

/// 标题字号（pt）。
pub(crate) const TITLE_SIZE: f32 = 11.0;
/// 序号标签字号（pt），按任务约定是 6pt。
pub(crate) const LABEL_SIZE: f32 = 6.0;
/// 页脚字号（pt）。
pub(crate) const FOOTER_SIZE: f32 = 7.0;

/// 标题基线相对页面顶边的下移量（pt）。
const TITLE_BASELINE_DROP: f32 = 8.0;
/// 页脚基线相对页面底边的上移量（pt）。
const FOOTER_BASELINE_RISE: f32 = 2.0;

/// 页脚提示文案。
///
/// 任务原意是「任意顺序 · ct recv · 打印保持 100%」，但标准 14 字体里的
/// Helvetica + WinAnsiEncoding 没有中日韩字形（PDF 需要内嵌 CJK 字体和
/// Adobe-GB1 CMap 才能写中文），所以这里用等价的英文表述，避免打印出乱码。
pub(crate) const FOOTER_HINT: &str = "ct recv - any order - print at 100%";

/// 一个网格单元格里图像与标签的落位。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell {
    /// 图像左下角 x（pt）。
    pub image_x: f32,
    /// 图像左下角 y（pt）。
    pub image_y: f32,
    /// 标签基线起点 x（pt）。
    pub label_x: f32,
    /// 标签基线 y（pt）。
    pub label_y: f32,
    /// 图像边长（pt）。二维码图像总是正方形。
    pub side: f32,
}

/// 一页上的 cols x rows 网格。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Grid {
    cols: u32,
    cell_width: f32,
    cell_height: f32,
    qr_side: f32,
    /// 网格区域的左下角。
    origin_x: f32,
    origin_y: f32,
    /// 网格区域高度（pt）。
    height: f32,
}

impl Grid {
    /// 取 (0, 0) 以外的值会被夹到 1，避免除零；`write_pdf` 在更上层直接拒绝 0。
    pub(crate) fn new(cols: u32, rows: u32) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let width = PAGE_WIDTH - 2.0 * PAGE_MARGIN;
        let height = PAGE_HEIGHT - 2.0 * PAGE_MARGIN - TITLE_BAND - FOOTER_BAND;
        let cell_width = width / cols as f32;
        let cell_height = height / rows as f32;
        // 二维码取正方形：横向受格宽限制，纵向还要给标签让出 LABEL_BAND。
        let qr_side = (cell_width - CELL_GAP)
            .min(cell_height - LABEL_BAND - CELL_GAP)
            .max(1.0);
        Self {
            cols,
            cell_width,
            cell_height,
            qr_side,
            origin_x: PAGE_MARGIN,
            origin_y: PAGE_MARGIN + FOOTER_BAND,
            height,
        }
    }

    /// 第 `slot` 格（行优先、自上而下）的落位；`label` 用来估算标签宽度做水平居中。
    pub(crate) fn cell(&self, slot: usize, label: &str) -> Cell {
        let col = slot as u32 % self.cols;
        let row = slot as u32 / self.cols;
        let left = self.origin_x + col as f32 * self.cell_width;
        let top = self.origin_y + self.height - row as f32 * self.cell_height;
        let image_x = left + (self.cell_width - self.qr_side) * 0.5;
        let image_y = top - self.qr_side;
        // 标签只含 '#' 和数字，Helvetica 里两者都是 0.556 em 的字宽。
        let label_width = label.chars().count() as f32 * 0.556 * LABEL_SIZE;
        Cell {
            image_x,
            image_y,
            label_x: left + (self.cell_width - label_width).max(0.0) * 0.5,
            // 基线再降低 LABEL_BAND 减去一点上间距，6pt 文字会落在图像下沿之外。
            label_y: image_y - LABEL_BAND + 2.0,
            side: self.qr_side,
        }
    }

    /// 标题基线 y（pt）。
    pub(crate) fn title_baseline(&self) -> f32 {
        PAGE_HEIGHT - PAGE_MARGIN - TITLE_BASELINE_DROP
    }

    /// 页脚基线 y（pt）。
    pub(crate) fn footer_baseline(&self) -> f32 {
        PAGE_MARGIN + FOOTER_BASELINE_RISE
    }

    /// 版心宽度（pt），用于截断过长的标题。
    pub(crate) fn content_width(&self) -> f32 {
        PAGE_WIDTH - 2.0 * PAGE_MARGIN
    }
}

/// 把 UTF-8 文本转成 WinAnsiEncoding 字节，无法表示的字符降级成 `?`。
pub(crate) fn win_ansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| win_ansi_byte(ch).unwrap_or(b'?'))
        .collect()
}

/// 单个字符到 WinAnsi（≈ CP1252）字节的映射；只覆盖实际会用到的可打印范围。
fn win_ansi_byte(ch: char) -> Option<u8> {
    let code = ch as u32;
    match code {
        // 可打印 ASCII。
        0x20..=0x7e => Some(code as u8),
        // CP1252 在 0xA0..=0xFF 与 Latin-1 完全一致，覆盖 · × é 之类。
        0xa0..=0xff => Some(code as u8),
        // CP1252 在 0x80..=0x9F 的排版符号。
        0x20ac => Some(0x80),
        0x201a => Some(0x82),
        0x0192 => Some(0x83),
        0x201e => Some(0x84),
        0x2026 => Some(0x85),
        0x2020 => Some(0x86),
        0x2021 => Some(0x87),
        0x02c6 => Some(0x88),
        0x2030 => Some(0x89),
        0x0160 => Some(0x8a),
        0x2039 => Some(0x8b),
        0x0152 => Some(0x8c),
        0x017d => Some(0x8e),
        0x2018 => Some(0x91),
        0x2019 => Some(0x92),
        0x201c => Some(0x93),
        0x201d => Some(0x94),
        0x2022 => Some(0x95),
        0x2013 => Some(0x96),
        0x2014 => Some(0x97),
        0x02dc => Some(0x98),
        0x2122 => Some(0x99),
        0x0161 => Some(0x9a),
        0x203a => Some(0x9b),
        0x0153 => Some(0x9c),
        0x017e => Some(0x9e),
        0x0178 => Some(0x9f),
        _ => None,
    }
}

/// 生成 PDF 字面量字符串 `(...)`，转义括号、反斜杠和非可打印字节。
pub(crate) fn pdf_literal(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 2);
    out.push('(');
    for &byte in bytes {
        match byte {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(byte as char);
            }
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\{byte:03o}")),
        }
    }
    out.push(')');
    out
}

/// 追加一条文字绘制指令（使用资源字典里的 `/F1`，即 Helvetica）。
pub(crate) fn show_text(out: &mut String, font_size: f32, x: f32, y: f32, text: &str) {
    let literal = pdf_literal(&win_ansi(text));
    out.push_str(&format!(
        "BT /F1 {font_size:.2} Tf 1 0 0 1 {x:.2} {y:.2} Tm {literal} Tj ET\n"
    ));
}

/// 按估算字宽截断过长标题，避免压到右边距之外。
pub(crate) fn truncate_to_width(text: &str, font_size: f32, max_width: f32) -> String {
    // Helvetica 的可打印字符平均约 0.55 em 宽，用来做保守估算。
    let max_chars = (max_width / (font_size * 0.55)).floor().max(1.0) as usize;
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('~');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a4_page_geometry_is_consistent() {
        // 10 mm 边距、5x7 网格下二维码应当接近正方形且不越界。
        let grid = Grid::new(5, 7);
        let cell = grid.cell(0, "#0000");
        assert!(
            cell.side > 90.0 && cell.side < 100.0,
            "side = {}",
            cell.side
        );
        assert!(cell.image_x > PAGE_MARGIN);
        assert!(cell.image_y > PAGE_MARGIN);
        let last = grid.cell(34, "#0034");
        assert!(last.image_y + last.side < PAGE_HEIGHT);
        assert!(last.image_x + last.side < PAGE_WIDTH);
        // 标签在图像下方，且不会被裁掉。
        assert!(last.label_y < last.image_y);
        assert!(last.label_y > PAGE_MARGIN);
    }

    #[test]
    fn grid_clamps_degenerate_dimensions() {
        let grid = Grid::new(0, 0);
        let cell = grid.cell(0, "#0000");
        assert!(cell.side >= 1.0);
    }

    #[test]
    fn win_ansi_keeps_ascii_and_degrades_cjk() {
        assert_eq!(win_ansi("Hello #0042"), b"Hello #0042".to_vec());
        // · 与 × 在 CP1252 里有对应字节。
        assert_eq!(win_ansi("\u{00b7}\u{00d7}"), vec![0xb7, 0xd7]);
        // 中文降级成 '?'，绝不产生非法字节。
        assert_eq!(win_ansi("\u{4e2d}\u{6587}"), b"??".to_vec());
    }

    #[test]
    fn literal_string_escapes_specials() {
        assert_eq!(pdf_literal(b"a(b)c\\"), "(a\\(b\\)c\\\\)");
        assert_eq!(pdf_literal(&[0x01]), "(\\001)");
    }

    #[test]
    fn truncation_respects_budget() {
        let long = "x".repeat(200);
        let cut = truncate_to_width(&long, TITLE_SIZE, 400.0);
        assert!(cut.chars().count() < long.chars().count());
        assert!(cut.ends_with('~'));
        assert_eq!(truncate_to_width("short", TITLE_SIZE, 400.0), "short");
    }
}
