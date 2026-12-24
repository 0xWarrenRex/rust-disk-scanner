use egui::{Pos2, Rect};

#[derive(Debug, Clone, Copy)]
pub struct TreemapItem {
    pub node_id: u32,
    pub size: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct TreemapRect {
    pub node_id: u32,
    pub rect: Rect,
}

/// Compute a Squarified Treemap layout for items sorted descending by `size`.
pub fn layout_treemap(items: &[TreemapItem], bounds: Rect, max_items: usize) -> Vec<TreemapRect> {
    if items.is_empty() || bounds.width() <= 2.0 || bounds.height() <= 2.0 {
        return Vec::new();
    }

    let capped: Vec<TreemapItem> = items
        .iter()
        .copied()
        .filter(|it| it.size > 0)
        .take(max_items)
        .collect();

    let total_size: f64 = capped.iter().map(|i| i.size as f64).sum();
    if total_size <= 0.0 {
        return Vec::new();
    }

    let total_area = (bounds.width() as f64) * (bounds.height() as f64);
    let scale = total_area / total_size;

    let areas: Vec<(TreemapItem, f64)> = capped
        .into_iter()
        .map(|it| (it, (it.size as f64) * scale))
        .collect();

    let mut out = Vec::with_capacity(areas.len());
    let mut rem_rect = bounds;
    let mut idx = 0;

    while idx < areas.len() && rem_rect.width() > 1.0 && rem_rect.height() > 1.0 {
        let short_side = (rem_rect.width().min(rem_rect.height())) as f64;
        if short_side <= 0.0 {
            break;
        }

        let mut row_end = idx + 1;
        let mut row_sum = areas[idx].1;
        let mut current_worst = worst_aspect(&areas[idx..row_end], row_sum, short_side);

        while row_end < areas.len() {
            let next_sum = row_sum + areas[row_end].1;
            let next_worst = worst_aspect(&areas[idx..=row_end], next_sum, short_side);
            if next_worst <= current_worst {
                row_sum = next_sum;
                current_worst = next_worst;
                row_end += 1;
            } else {
                break;
            }
        }

        rem_rect = place_row(&areas[idx..row_end], row_sum, rem_rect, &mut out);
        idx = row_end;
    }

    out
}

fn worst_aspect(row: &[(TreemapItem, f64)], row_sum: f64, side: f64) -> f64 {
    if row.is_empty() || row_sum <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let side_sq = side * side;
    let sum_sq = row_sum * row_sum;
    let mut max_a = 0.0_f64;
    let mut min_a = f64::INFINITY;
    for &(_, area) in row {
        if area > max_a {
            max_a = area;
        }
        if area < min_a {
            min_a = area;
        }
    }
    if min_a <= 0.0 {
        return f64::INFINITY;
    }
    let r1 = (side_sq * max_a) / sum_sq;
    let r2 = sum_sq / (side_sq * min_a);
    r1.max(r2)
}

fn place_row(
    row: &[(TreemapItem, f64)],
    row_sum: f64,
    bounds: Rect,
    out: &mut Vec<TreemapRect>,
) -> Rect {
    let w = bounds.width() as f64;
    let h = bounds.height() as f64;

    if w >= h {
        // Lay out a vertical strip on the left
        let strip_w = if h > 0.0 { (row_sum / h).min(w) } else { 0.0 };
        let mut y = bounds.top() as f64;
        for &(item, area) in row {
            let item_h = if strip_w > 0.0 { area / strip_w } else { 0.0 };
            let r = Rect::from_min_max(
                Pos2::new(bounds.left(), y as f32),
                Pos2::new((bounds.left() as f64 + strip_w) as f32, (y + item_h) as f32),
            );
            out.push(TreemapRect {
                node_id: item.node_id,
                rect: r,
            });
            y += item_h;
        }
        Rect::from_min_max(
            Pos2::new((bounds.left() as f64 + strip_w) as f32, bounds.top()),
            bounds.max,
        )
    } else {
        // Lay out a horizontal strip on the top
        let strip_h = if w > 0.0 { (row_sum / w).min(h) } else { 0.0 };
        let mut x = bounds.left() as f64;
        for &(item, area) in row {
            let item_w = if strip_h > 0.0 { area / strip_h } else { 0.0 };
            let r = Rect::from_min_max(
                Pos2::new(x as f32, bounds.top()),
                Pos2::new((x + item_w) as f32, (bounds.top() as f64 + strip_h) as f32),
            );
            out.push(TreemapRect {
                node_id: item.node_id,
                rect: r,
            });
            x += item_w;
        }
        Rect::from_min_max(
            Pos2::new(bounds.left(), (bounds.top() as f64 + strip_h) as f32),
            bounds.max,
        )
    }
}
