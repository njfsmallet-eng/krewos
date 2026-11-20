//! Pure-Rust lossless screen differ: fast vertical scroll (`CopyRect`) detection + exact
//! `32x32` tile diff and minimal dirty-rectangle merging.
//!
//! Guarantees bit-exact canvas reconstruction: whenever a `CopyRect` is emitted, it is applied to
//! the internal reference framebuffer before computing dirty tiles, so any sticky header, fixed
//! sidebar, floating tooltip, or animated widget overlapping the scroll zone is automatically
//! patched on top with zero visual drift.

/// Tile dimension in pixels for exact diffing and dirty-rectangle merging.
pub const DIFF_TILE_SIZE: usize = 32;

/// Minimum vertical scroll span worth emitting a `CopyRect` for.
const MIN_SCROLL_CHANGED_ROWS: usize = 48;
const MIN_SCROLL_COPY_WIDTH: usize = 128;
const MIN_SCROLL_COPY_HEIGHT: usize = 96;
const MIN_SCROLL_VOTES: usize = 20;
const MAX_SCROLL_DY: isize = 720;

/// GPU-accelerated self-blit command (`ctx.drawImage(canvas, src_x, src_y, w, h, dst_x, dst_y, w, h)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyRectOp {
    pub src_x: u16,
    pub src_y: u16,
    pub dst_x: u16,
    pub dst_y: u16,
    pub width: u16,
    pub height: u16,
}

/// Lossless dirty rectangle to encode as PNG and draw at `(x, y)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl DirtyRect {
    pub fn area(self) -> usize {
        usize::from(self.width) * usize::from(self.height)
    }
}

/// Result of diffing the current framebuffer against the previous reference frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameDiff {
    pub copy_rect: Option<CopyRectOp>,
    pub dirty_rects: Vec<DirtyRect>,
}

impl FrameDiff {
    pub fn is_empty(&self) -> bool {
        self.copy_rect.is_none() && self.dirty_rects.is_empty()
    }
}

/// Apply a `CopyRectOp` in-place on a BGRX framebuffer (`width * height * 4` bytes), matching
/// HTML5 `<canvas>` `drawImage(canvas, ...)` semantics for overlapping vertical/horizontal regions.
pub fn apply_copy_rect_bgrx(buf: &mut [u8], screen_w: u16, screen_h: u16, op: CopyRectOp) {
    let sw = usize::from(screen_w);
    let sh = usize::from(screen_h);
    let stride = sw * 4;
    if buf.len() < stride * sh {
        return;
    }
    let sx = usize::from(op.src_x);
    let sy = usize::from(op.src_y);
    let dx = usize::from(op.dst_x);
    let dy = usize::from(op.dst_y);
    let w = usize::from(op.width);
    let h = usize::from(op.height);
    if w == 0 || h == 0 || sx + w > sw || sy + h > sh || dx + w > sw || dy + h > sh {
        return;
    }
    let row_bytes = w * 4;
    if dy <= sy {
        for row in 0..h {
            let src_off = (sy + row) * stride + sx * 4;
            let dst_off = (dy + row) * stride + dx * 4;
            buf.copy_within(src_off..src_off + row_bytes, dst_off);
        }
    } else {
        for row in (0..h).rev() {
            let src_off = (sy + row) * stride + sx * 4;
            let dst_off = (dy + row) * stride + dx * 4;
            buf.copy_within(src_off..src_off + row_bytes, dst_off);
        }
    }
}

/// Reusable lossless screen differ holding the last committed reference framebuffer.
pub struct FrameDiffer {
    width: u16,
    height: u16,
    prev_bgrx: Vec<u8>,
    row_changed: Vec<bool>,
    dirty_tiles: Vec<bool>,
    votes: Vec<u32>,
}

impl Default for FrameDiffer {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDiffer {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            prev_bgrx: Vec::new(),
            row_changed: Vec::new(),
            dirty_tiles: Vec::new(),
            votes: Vec::new(),
        }
    }

    /// Reset reference state (e.g. after XRandR display resize).
    pub fn reset(&mut self) {
        self.width = 0;
        self.height = 0;
        self.prev_bgrx.clear();
    }

    /// Whether a reference frame of exact `(width, height)` is already stored.
    pub fn has_reference(&self, width: u16, height: u16) -> bool {
        self.width == width
            && self.height == height
            && self.prev_bgrx.len() == usize::from(width) * usize::from(height) * 4
    }

    /// Store `curr_bgrx` directly as the new reference frame (used when emitting a full frame to
    /// the very first client without computing a delta).
    pub fn commit_full_frame(&mut self, width: u16, height: u16, curr_bgrx: &[u8]) {
        let expected = usize::from(width) * usize::from(height) * 4;
        if curr_bgrx.len() < expected {
            return;
        }
        self.width = width;
        self.height = height;
        self.prev_bgrx.clear();
        self.prev_bgrx.extend_from_slice(&curr_bgrx[..expected]);
    }

    /// Compute the lossless `FrameDiff` transforming the stored reference framebuffer into
    /// `curr_bgrx`, and advance the stored reference to `curr_bgrx`.
    pub fn diff_and_commit(&mut self, width: u16, height: u16, curr_bgrx: &[u8]) -> FrameDiff {
        let w = usize::from(width);
        let h = usize::from(height);
        let stride = w * 4;
        let expected = stride * h;
        if w == 0 || h == 0 || curr_bgrx.len() < expected {
            return FrameDiff {
                copy_rect: None,
                dirty_rects: Vec::new(),
            };
        }
        let curr = &curr_bgrx[..expected];

        if !self.has_reference(width, height) {
            self.commit_full_frame(width, height, curr);
            return FrameDiff {
                copy_rect: None,
                dirty_rects: vec![DirtyRect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                }],
            };
        }

        // 1. Fast SIMD row comparison pass.
        self.row_changed.resize(h, false);
        let mut first_changed: Option<usize> = None;
        let mut last_changed: usize = 0;
        let mut changed_rows: usize = 0;
        for y in 0..h {
            let off = y * stride;
            let diff = curr[off..off + stride] != self.prev_bgrx[off..off + stride];
            self.row_changed[y] = diff;
            if diff {
                if first_changed.is_none() {
                    first_changed = Some(y);
                }
                last_changed = y;
                changed_rows += 1;
            }
        }

        let Some(y_start) = first_changed else {
            return FrameDiff {
                copy_rect: None,
                dirty_rects: Vec::new(),
            };
        };

        // 2. Detect dominant vertical scroll shift and compute exact CopyRect bounding box.
        let copy_rect = if changed_rows >= MIN_SCROLL_CHANGED_ROWS && w >= 160 && h >= 160 {
            self.detect_vertical_scroll(w, h, curr, y_start, last_changed)
        } else {
            None
        };

        if let Some(op) = copy_rect {
            apply_copy_rect_bgrx(&mut self.prev_bgrx, width, height, op);
        }

        // 3. Exact 32x32 tile diff against the (post-CopyRect) reference buffer.
        let cols = w.div_ceil(DIFF_TILE_SIZE);
        let rows = h.div_ceil(DIFF_TILE_SIZE);
        self.dirty_tiles.clear();
        self.dirty_tiles.resize(cols * rows, false);

        let mut dirty_tile_count = 0usize;
        for ty in 0..rows {
            let py0 = ty * DIFF_TILE_SIZE;
            let py1 = (py0 + DIFF_TILE_SIZE).min(h);
            for tx in 0..cols {
                let px0 = tx * DIFF_TILE_SIZE;
                let px1 = (px0 + DIFF_TILE_SIZE).min(w);
                let byte_x0 = px0 * 4;
                let byte_x1 = px1 * 4;
                let mut tile_diff = false;
                for y in py0..py1 {
                    let row_off = y * stride;
                    if curr[row_off + byte_x0..row_off + byte_x1]
                        != self.prev_bgrx[row_off + byte_x0..row_off + byte_x1]
                    {
                        tile_diff = true;
                        break;
                    }
                }
                if tile_diff {
                    self.dirty_tiles[ty * cols + tx] = true;
                    dirty_tile_count += 1;
                }
            }
        }

        // Commit current framebuffer as new reference.
        self.prev_bgrx.copy_from_slice(curr);

        if dirty_tile_count == 0 {
            return FrameDiff {
                copy_rect,
                dirty_rects: Vec::new(),
            };
        }

        let dirty_rects = merge_dirty_tiles(&self.dirty_tiles, cols, rows, width, height);
        FrameDiff {
            copy_rect,
            dirty_rects,
        }
    }

    fn detect_vertical_scroll(
        &mut self,
        w: usize,
        h: usize,
        curr: &[u8],
        y_start: usize,
        y_end: usize,
    ) -> Option<CopyRectOp> {
        let stride = w * 4;
        let max_dy = ((h as isize) * 3 / 4).clamp(32, MAX_SCROLL_DY);
        let vote_len = (2 * max_dy + 1) as usize;
        self.votes.clear();
        self.votes.resize(vote_len, 0);

        // Probe 4 horizontal segments spread across the content area (skipping edges/scrollbar).
        let usable_w = w.saturating_sub(48);
        let seg_w = (usable_w / 5).clamp(32, 96);
        let probe_xs = [
            16 + usable_w / 6,
            16 + (usable_w * 2) / 5,
            16 + (usable_w * 3) / 5,
            16 + (usable_w * 4) / 5 - seg_w / 2,
        ];

        // Small open-addressing table per probe (2048 slots -> fits in L1 cache, zero heap churn).
        const TABLE_BITS: usize = 11;
        const TABLE_SIZE: usize = 1 << TABLE_BITS;
        const TABLE_MASK: usize = TABLE_SIZE - 1;
        let mut table = [(0u64, u16::MAX); TABLE_SIZE];

        for &px in &probe_xs {
            if px + seg_w > w.saturating_sub(20) {
                continue;
            }
            let bx0 = px * 4;
            let bx1 = (px + seg_w) * 4;
            table.fill((0, u16::MAX));

            // Insert informative previous rows into hash table (step every 2 rows for 2x speed
            // while still hitting every text line and image band).
            let mut y = y_start;
            while y <= y_end {
                let off = y * stride;
                let prev_seg = &self.prev_bgrx[off + bx0..off + bx1];
                let curr_seg = &curr[off + bx0..off + bx1];
                if prev_seg != curr_seg && segment_has_entropy(prev_seg) {
                    let hash = hash_segment_fnv1a(prev_seg);
                    let mut slot = (hash as usize) & TABLE_MASK;
                    for _ in 0..4 {
                        if table[slot].1 == u16::MAX {
                            table[slot] = (hash, y as u16);
                            break;
                        }
                        if table[slot].0 == hash {
                            // Duplicate line (e.g. repeating pattern): mark ambiguous so we don't misvote.
                            table[slot].1 = u16::MAX - 1;
                            break;
                        }
                        slot = (slot + 1) & TABLE_MASK;
                    }
                }
                y += 1;
            }

            // Probe current rows against previous hash table.
            for dst_y in y_start..=y_end {
                let off = dst_y * stride;
                let prev_seg = &self.prev_bgrx[off + bx0..off + bx1];
                let curr_seg = &curr[off + bx0..off + bx1];
                if curr_seg == prev_seg || !segment_has_entropy(curr_seg) {
                    continue;
                }
                let hash = hash_segment_fnv1a(curr_seg);
                let mut slot = (hash as usize) & TABLE_MASK;
                for _ in 0..4 {
                    let entry = table[slot];
                    if entry.1 == u16::MAX {
                        break;
                    }
                    if entry.0 == hash {
                        if entry.1 < u16::MAX - 1 {
                            let src_y = usize::from(entry.1);
                            let dy = (dst_y as isize) - (src_y as isize);
                            if dy != 0 && dy.abs() <= max_dy {
                                let src_off = src_y * stride;
                                if curr_seg == &self.prev_bgrx[src_off + bx0..src_off + bx1] {
                                    self.votes[(dy + max_dy) as usize] += 1;
                                }
                            }
                        }
                        break;
                    }
                    slot = (slot + 1) & TABLE_MASK;
                }
            }
        }

        // Find dominant shift `dy`.
        let mut best_dy: isize = 0;
        let mut best_votes: u32 = 0;
        for (idx, &v) in self.votes.iter().enumerate() {
            if v > best_votes {
                best_votes = v;
                best_dy = (idx as isize) - max_dy;
            }
        }
        if best_dy == 0 || (best_votes as usize) < MIN_SCROLL_VOTES {
            return None;
        }

        // Determine exact shifted column span `(x0..x1)` and row span `(y0..y1)` so fixed sidebars,
        // sticky headers, Chromium omnibox, and scrollbars stay outside the CopyRect.
        let cols = w / DIFF_TILE_SIZE;
        if cols < 4 {
            return None;
        }
        let mut col_shifted_changed = vec![0usize; cols];
        let mut col_unshifted_mismatch = vec![0usize; cols];

        // Sample rows inside `y_start..=y_end` (stride 2 rows for speed) to classify each 32px column.
        let mut dst_y = y_start;
        while dst_y <= y_end {
            let src_y_signed = (dst_y as isize) - best_dy;
            if src_y_signed >= 0 && (src_y_signed as usize) < h {
                let src_y = src_y_signed as usize;
                let dst_off = dst_y * stride;
                let src_off = src_y * stride;
                for tx in 0..cols {
                    let bx0 = tx * DIFF_TILE_SIZE * 4;
                    let bx1 = bx0 + DIFF_TILE_SIZE * 4;
                    let c_slice = &curr[dst_off + bx0..dst_off + bx1];
                    let p_same = &self.prev_bgrx[dst_off + bx0..dst_off + bx1];
                    if c_slice != p_same {
                        let p_shifted = &self.prev_bgrx[src_off + bx0..src_off + bx1];
                        if c_slice == p_shifted {
                            col_shifted_changed[tx] += 1;
                        } else {
                            col_unshifted_mismatch[tx] += 1;
                        }
                    }
                }
            }
            dst_y += 2;
        }

        // Pick the widest contiguous horizontal band of columns that genuinely scrolled.
        let mut best_c0 = 0usize;
        let mut best_c1 = 0usize;
        let mut cur_c0: Option<usize> = None;
        for tx in 0..=cols {
            let is_scroll_col = tx < cols
                && col_shifted_changed[tx] >= 8
                && col_shifted_changed[tx] * 2 >= col_unshifted_mismatch[tx];
            if is_scroll_col {
                if cur_c0.is_none() {
                    cur_c0 = Some(tx);
                }
            } else if let Some(start) = cur_c0.take()
                && tx - start > best_c1 - best_c0
            {
                best_c0 = start;
                best_c1 = tx;
            }
        }

        let copy_x0 = best_c0 * DIFF_TILE_SIZE;
        let copy_x1 = best_c1 * DIFF_TILE_SIZE;
        let copy_w = copy_x1.saturating_sub(copy_x0);
        if copy_w < MIN_SCROLL_COPY_WIDTH {
            return None;
        }

        // Now find the tightest contiguous vertical span `copy_y0..copy_y1` where rows match `prev[y - best_dy]`.
        let bx0 = copy_x0 * 4;
        let bx1 = copy_x1 * 4;
        let col_count = best_c1 - best_c0;
        let min_matching_cols = (col_count * 70 / 100).max(1);

        let mut best_y0 = 0usize;
        let mut best_y1 = 0usize;
        let mut best_changed_matches = 0usize;
        let mut run_start: Option<usize> = None;
        let mut run_changed_matches = 0usize;

        let valid_y_min = if best_dy > 0 { best_dy as usize } else { 0 };
        let valid_y_max = if best_dy < 0 {
            h.saturating_sub(best_dy.unsigned_abs())
        } else {
            h
        };
        let scan_start = y_start.max(valid_y_min);
        let scan_end = (y_end + 1).min(valid_y_max);

        for row_y in scan_start..=scan_end {
            let row_ok = if row_y < scan_end {
                let src_y = ((row_y as isize) - best_dy) as usize;
                let dst_off = row_y * stride;
                let src_off = src_y * stride;
                let mut match_cols = 0usize;
                let mut changed_match = false;
                for tx in best_c0..best_c1 {
                    let cx0 = tx * DIFF_TILE_SIZE * 4;
                    let cx1 = cx0 + DIFF_TILE_SIZE * 4;
                    let c_slice = &curr[dst_off + cx0..dst_off + cx1];
                    let p_shifted = &self.prev_bgrx[src_off + cx0..src_off + cx1];
                    if c_slice == p_shifted {
                        match_cols += 1;
                        if !changed_match
                            && c_slice != &self.prev_bgrx[dst_off + cx0..dst_off + cx1]
                        {
                            changed_match = true;
                        }
                    }
                }
                if match_cols >= min_matching_cols {
                    if changed_match {
                        run_changed_matches += 1;
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if row_ok {
                if run_start.is_none() {
                    run_start = Some(row_y);
                }
            } else if let Some(start) = run_start.take() {
                let run_h = row_y - start;
                if run_h > best_y1.saturating_sub(best_y0) && run_changed_matches >= 16 {
                    best_y0 = start;
                    best_y1 = row_y;
                    best_changed_matches = run_changed_matches;
                }
                run_changed_matches = 0;
            }
        }

        let copy_h = best_y1.saturating_sub(best_y0);
        if copy_h < MIN_SCROLL_COPY_HEIGHT || best_changed_matches < 16 {
            return None;
        }

        // Trim leading/trailing rows in `best_y0..best_y1` that didn't actually change so we don't
        // unnecessarily include static background bands adjacent to headers/footers.
        while best_y0 < best_y1 {
            let off = best_y0 * stride;
            if curr[off + bx0..off + bx1] != self.prev_bgrx[off + bx0..off + bx1] {
                break;
            }
            best_y0 += 1;
        }
        while best_y1 > best_y0 {
            let off = (best_y1 - 1) * stride;
            if curr[off + bx0..off + bx1] != self.prev_bgrx[off + bx0..off + bx1] {
                break;
            }
            best_y1 -= 1;
        }

        let final_h = best_y1.saturating_sub(best_y0);
        if final_h < MIN_SCROLL_COPY_HEIGHT {
            return None;
        }
        let src_y = ((best_y0 as isize) - best_dy) as usize;
        if src_y + final_h > h || best_y0 + final_h > h {
            return None;
        }

        Some(CopyRectOp {
            src_x: copy_x0 as u16,
            src_y: src_y as u16,
            dst_x: copy_x0 as u16,
            dst_y: best_y0 as u16,
            width: copy_w as u16,
            height: final_h as u16,
        })
    }
}

/// Returns `true` if a BGRX row segment has enough horizontal color variation (not a solid-color
/// blank margin) to safely vote for vertical scroll offsets.
#[inline]
fn segment_has_entropy(seg: &[u8]) -> bool {
    let mut transitions = 0usize;
    let mut prev_px: Option<&[u8]> = None;
    let mut i = 0usize;
    while i + 4 <= seg.len() {
        let px = &seg[i..i + 3]; // compare B,G,R
        if let Some(prev) = prev_px
            && px != prev
        {
            transitions += 1;
            if transitions >= 3 {
                return true;
            }
        }
        prev_px = Some(px);
        i += 16; // sample every 4 pixels
    }
    false
}

/// Fast 64-bit FNV-1a hash over a BGRX row segment.
#[inline]
fn hash_segment_fnv1a(seg: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in seg.as_chunks::<8>().0 {
        let word = u64::from_ne_bytes(*chunk);
        h ^= word;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Merge dirty `32x32` tiles into compact non-overlapping (or minimal-waste) pixel rectangles.
fn merge_dirty_tiles(
    dirty: &[bool],
    cols: usize,
    rows: usize,
    screen_w: u16,
    screen_h: u16,
) -> Vec<DirtyRect> {
    #[derive(Clone, Copy)]
    struct TileRect {
        tx0: usize,
        ty0: usize,
        tx1: usize, // exclusive
        ty1: usize, // exclusive
        dirty_count: usize,
    }

    let mut active: Vec<TileRect> = Vec::new();
    let mut finished: Vec<TileRect> = Vec::new();

    for ty in 0..rows {
        // Build horizontal runs on row `ty`, bridging 1-tile (32px) gaps to keep text lines unified.
        let mut runs: Vec<(usize, usize, usize)> = Vec::new(); // (tx0, tx1, dirty_tiles)
        let mut tx = 0usize;
        while tx < cols {
            if !dirty[ty * cols + tx] {
                tx += 1;
                continue;
            }
            let start = tx;
            let mut end = tx + 1;
            let mut count = 1usize;
            while end < cols {
                if dirty[ty * cols + end] {
                    count += 1;
                    end += 1;
                } else if end + 1 < cols && dirty[ty * cols + end + 1] {
                    // Bridge a single clean tile gap.
                    end += 1;
                } else {
                    break;
                }
            }
            runs.push((start, end, count));
            tx = end;
        }

        let mut next_active: Vec<TileRect> = Vec::new();
        let mut run_used = vec![false; runs.len()];

        for rect in active.drain(..) {
            // Try extending `rect` downward with matching/compatible runs on row `ty`.
            let mut merged_run: Option<usize> = None;
            for (idx, &(rx0, rx1, rcount)) in runs.iter().enumerate() {
                if run_used[idx] {
                    continue;
                }
                let overlaps = rx0 <= rect.tx1 && rx1 >= rect.tx0;
                if !overlaps {
                    continue;
                }
                let nx0 = rect.tx0.min(rx0);
                let nx1 = rect.tx1.max(rx1);
                let nh = rect.ty1 - rect.ty0 + 1;
                let new_area = (nx1 - nx0) * nh;
                let new_dirty = rect.dirty_count + rcount;
                // Exact span match always merges; slightly wider/narrower merges if waste <= 25%.
                if (rx0 == rect.tx0 && rx1 == rect.tx1) || new_dirty * 4 >= new_area * 3 {
                    merged_run = Some(idx);
                    break;
                }
            }
            if let Some(idx) = merged_run {
                run_used[idx] = true;
                let (rx0, rx1, rcount) = runs[idx];
                next_active.push(TileRect {
                    tx0: rect.tx0.min(rx0),
                    ty0: rect.ty0,
                    tx1: rect.tx1.max(rx1),
                    ty1: ty + 1,
                    dirty_count: rect.dirty_count + rcount,
                });
            } else {
                finished.push(rect);
            }
        }

        for (idx, &(rx0, rx1, rcount)) in runs.iter().enumerate() {
            if !run_used[idx] {
                next_active.push(TileRect {
                    tx0: rx0,
                    ty0: ty,
                    tx1: rx1,
                    ty1: ty + 1,
                    dirty_count: rcount,
                });
            }
        }
        active = next_active;
    }
    finished.extend(active);

    let sw = usize::from(screen_w);
    let sh = usize::from(screen_h);
    let total_screen_area = sw * sh;
    let mut pixel_rects: Vec<DirtyRect> = Vec::with_capacity(finished.len());
    let mut sum_area = 0usize;

    for r in finished {
        let x0 = r.tx0 * DIFF_TILE_SIZE;
        let y0 = r.ty0 * DIFF_TILE_SIZE;
        let x1 = (r.tx1 * DIFF_TILE_SIZE).min(sw);
        let y1 = (r.ty1 * DIFF_TILE_SIZE).min(sh);
        if x1 > x0 && y1 > y0 {
            let dr = DirtyRect {
                x: x0 as u16,
                y: y0 as u16,
                width: (x1 - x0) as u16,
                height: (y1 - y0) as u16,
            };
            sum_area += dr.area();
            pixel_rects.push(dr);
        }
    }

    // If most of the viewport changed (e.g. full page navigation), emit one unified full-screen
    // PNG for better compression and single `createImageBitmap` decode.
    if pixel_rects.len() > 1
        && (sum_area * 100 >= total_screen_area * 75
            || (pixel_rects.len() > 16 && sum_area * 100 >= total_screen_area * 55))
    {
        return vec![DirtyRect {
            x: 0,
            y: 0,
            width: screen_w,
            height: screen_h,
        }];
    }

    pixel_rects
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render a synthetic rich webpage with:
    /// - fixed top toolbar (`0..80`)
    /// - fixed left sidebar (`0..160`)
    /// - fixed right scrollbar (`w-16..w`)
    /// - scrollable textured article content (`160..w-16, 80..h`) at vertical offset `scroll_y`
    fn make_webpage_frame(w: u16, h: u16, scroll_y: usize) -> Vec<u8> {
        let wu = usize::from(w);
        let hu = usize::from(h);
        let mut buf = vec![0u8; wu * hu * 4];
        for y in 0..hu {
            for x in 0..wu {
                let off = (y * wu + x) * 4;
                if y < 80 {
                    // Fixed Chromium chrome
                    buf[off] = 28;
                    buf[off + 1] = 24;
                    buf[off + 2] = 22;
                    buf[off + 3] = 255;
                } else if x < 160 {
                    // Fixed left sidebar
                    buf[off] = ((x * 3 + y * 5) & 0xff) as u8;
                    buf[off + 1] = 40;
                    buf[off + 2] = 50;
                    buf[off + 3] = 255;
                } else if x >= wu - 16 {
                    // Right scrollbar thumb moves with scroll_y
                    let thumb_y = 80 + (scroll_y / 4) % (hu - 120);
                    let in_thumb = y >= thumb_y && y < thumb_y + 40;
                    let c = if in_thumb { 140 } else { 20 };
                    buf[off] = c;
                    buf[off + 1] = c;
                    buf[off + 2] = c;
                    buf[off + 3] = 255;
                } else {
                    // Scrollable article with distinct text-like horizontal patterns per virtual row
                    let vy = (y - 80) + scroll_y;
                    let is_text_band = (vy % 24) < 12;
                    if is_text_band {
                        let hash = (vy.wrapping_mul(2654435761) ^ (x.wrapping_mul(37))) >> 8;
                        buf[off] = (hash & 0xff) as u8;
                        buf[off + 1] = ((hash >> 3) & 0xff) as u8;
                        buf[off + 2] = ((hash >> 7) & 0xff) as u8;
                    } else {
                        buf[off] = 16;
                        buf[off + 1] = 14;
                        buf[off + 2] = 12;
                    }
                    buf[off + 3] = 255;
                }
            }
        }
        buf
    }

    /// Simulate client `<canvas>` applying `FrameDiff` to `canvas_bgrx` and assert bit-exact match.
    fn apply_diff_and_assert_exact(
        canvas: &mut [u8],
        w: u16,
        h: u16,
        curr: &[u8],
        diff: &FrameDiff,
    ) {
        let wu = usize::from(w);
        let stride = wu * 4;
        if let Some(op) = diff.copy_rect {
            apply_copy_rect_bgrx(canvas, w, h, op);
        }
        for r in &diff.dirty_rects {
            let x0 = usize::from(r.x);
            let y0 = usize::from(r.y);
            let rw = usize::from(r.width);
            let rh = usize::from(r.height);
            for row in 0..rh {
                let off = (y0 + row) * stride + x0 * 4;
                canvas[off..off + rw * 4].copy_from_slice(&curr[off..off + rw * 4]);
            }
        }
        assert_eq!(
            canvas, curr,
            "simulated client canvas must match server framebuffer bit-for-bit"
        );
    }

    #[test]
    fn identical_frame_emits_zero_ops_and_cursor_blink_emits_single_tiny_rect() {
        let (w, h) = (800u16, 600u16);
        let f1 = make_webpage_frame(w, h, 0);
        let mut differ = FrameDiffer::new();

        let first = differ.diff_and_commit(w, h, &f1);
        assert!(first.copy_rect.is_none());
        assert_eq!(first.dirty_rects.len(), 1);
        assert_eq!(first.dirty_rects[0].width, w);
        assert_eq!(first.dirty_rects[0].height, h);

        let idle = differ.diff_and_commit(w, h, &f1);
        assert!(idle.is_empty());

        // Blink a 2x16 text cursor inside the page.
        let mut f2 = f1.clone();
        for y in 210..226 {
            for x in 300..302 {
                let off = (y * usize::from(w) + x) * 4;
                f2[off] = 255;
                f2[off + 1] = 255;
                f2[off + 2] = 255;
            }
        }
        let mut client = f1.clone();
        let blink = differ.diff_and_commit(w, h, &f2);
        assert!(blink.copy_rect.is_none());
        assert_eq!(blink.dirty_rects.len(), 1);
        assert!(
            blink.dirty_rects[0].area() <= 64 * 64,
            "cursor blink must only send a tiny dirty rect, got {:?}",
            blink.dirty_rects[0]
        );
        apply_diff_and_assert_exact(&mut client, w, h, &f2, &blink);
    }

    #[test]
    fn smooth_scroll_down_and_up_with_fixed_chrome_and_sidebar_uses_copy_rect_and_is_bit_exact() {
        let (w, h) = (1024u16, 768u16);
        let f0 = make_webpage_frame(w, h, 200);
        let f_down = make_webpage_frame(w, h, 237); // non-tile-aligned smooth scroll down by 37px
        let f_up = make_webpage_frame(w, h, 185); // smooth scroll back up by 52px

        let mut differ = FrameDiffer::new();
        let _ = differ.diff_and_commit(w, h, &f0);
        let mut client = f0.clone();

        // Scroll down by 37px (content shifts UP -> dst_y < src_y).
        let diff_down = differ.diff_and_commit(w, h, &f_down);
        let cr_down = diff_down.copy_rect.expect("scroll down must emit CopyRect");
        assert_eq!(
            (cr_down.dst_y as isize) - (cr_down.src_y as isize),
            -37,
            "CopyRect must detect exact -37px vertical shift"
        );
        assert!(
            cr_down.src_x >= 160,
            "CopyRect must exclude fixed left sidebar (got src_x={})",
            cr_down.src_x
        );
        assert!(
            cr_down.dst_y >= 80,
            "CopyRect must exclude fixed top chrome (got dst_y={})",
            cr_down.dst_y
        );
        let dirty_area_down: usize = diff_down.dirty_rects.iter().map(|r| r.area()).sum();
        assert!(
            dirty_area_down < usize::from(w) * usize::from(h) / 5,
            "dirty pixels after CopyRect must be < 20% of screen (got {dirty_area_down})"
        );
        apply_diff_and_assert_exact(&mut client, w, h, &f_down, &diff_down);

        // Scroll up by 52px (content shifts DOWN -> dst_y > src_y).
        let diff_up = differ.diff_and_commit(w, h, &f_up);
        let cr_up = diff_up.copy_rect.expect("scroll up must emit CopyRect");
        assert_eq!(
            (cr_up.dst_y as isize) - (cr_up.src_y as isize),
            52,
            "CopyRect must detect exact +52px vertical shift"
        );
        apply_diff_and_assert_exact(&mut client, w, h, &f_up, &diff_up);
    }

    #[test]
    fn floating_overlay_inside_scrolled_region_is_patched_bit_exact() {
        let (w, h) = (1024u16, 768u16);
        let f0 = make_webpage_frame(w, h, 100);
        let mut f1 = make_webpage_frame(w, h, 145);
        // Paint a fixed floating modal/toast right in the middle of the scrolled article!
        for y in 300..360 {
            for x in 420..580 {
                let off = (y * usize::from(w) + x) * 4;
                f1[off] = 200;
                f1[off + 1] = 80;
                f1[off + 2] = 40;
                f1[off + 3] = 255;
            }
        }

        let mut differ = FrameDiffer::new();
        let _ = differ.diff_and_commit(w, h, &f0);
        let mut client = f0.clone();

        let diff = differ.diff_and_commit(w, h, &f1);
        assert!(diff.copy_rect.is_some());
        apply_diff_and_assert_exact(&mut client, w, h, &f1, &diff);
    }
}
