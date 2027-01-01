use std::io::Cursor;

const SIDE: usize = 88;

fn tray_alpha(png: &[u8]) -> Vec<u8> {
    let mut reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((frame.width, frame.height), (SIDE as u32, SIDE as u32));
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    assert_eq!(frame.bit_depth, png::BitDepth::Eight);
    pixels[..frame.buffer_size()]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|rgba| rgba[3])
        .collect()
}

fn assert_tray_footprint(alpha: &[u8]) {
    let (mut left, mut top) = (SIDE, SIDE);
    let (mut right, mut bottom) = (0, 0);
    for (index, &opacity) in alpha.iter().enumerate() {
        let (x, y) = (index % SIDE, index / SIDE);
        if opacity >= 128 {
            left = left.min(x);
            right = right.max(x + 1);
            top = top.min(y);
            bottom = bottom.max(y + 1);
        }
    }

    // Both final templates share a centered 72 × 64 px footprint.
    assert_eq!((left, top, right, bottom), (8, 12, 80, 76));
    let area = f64::from(alpha.iter().map(|&opacity| u32::from(opacity)).sum::<u32>()) / 255.0;
    let reference_area = 2119.50;
    assert!(
        (area / reference_area - 1.0).abs() <= 0.01,
        "painted area {area:.1}px²"
    );
}

#[test]
fn normal_template_matches_the_shared_optical_footprint() {
    assert_tray_footprint(&tray_alpha(include_bytes!("../icons/mesh.png")));
}

#[test]
fn attention_template_adds_an_alert_badge_to_the_unchanged_mesh_symbol() {
    let normal = tray_alpha(include_bytes!("../icons/mesh.png"));
    let attention = tray_alpha(include_bytes!("../icons/mesh-attention.png"));

    // Check the source PNG and box-filtered 2× and 1× rasters. Compare sums
    // before averaging so even a fractional opacity difference is detected.
    for scale in [1, 2, 4] {
        let side = SIDE / scale;
        let sample = |alpha: &[u8], x: usize, y: usize| {
            alpha
                .as_chunks::<SIDE>()
                .0
                .iter()
                .skip(y * scale)
                .take(scale)
                .flat_map(|row| &row[x * scale..(x + 1) * scale])
                .map(|&opacity| u32::from(opacity))
                .sum::<u32>()
        };
        let mut badge_rows = vec![false; side];
        for (y, has_badge) in badge_rows.iter_mut().enumerate() {
            for x in 0..side {
                let plain = sample(&normal, x, y);
                let marked = sample(&attention, x, y);
                let in_badge = (68..80).contains(&(x * scale)) && (44..72).contains(&(y * scale));
                if !in_badge || plain > 0 {
                    assert_eq!(
                        plain, marked,
                        "mesh symbol differs at ({x}, {y}), scale {scale}"
                    );
                } else {
                    *has_badge |= marked >= 128 * (scale * scale) as u32;
                }
            }
        }
        let runs: Vec<_> = badge_rows
            .split(|&row| !row)
            .filter(|run| !run.is_empty())
            .map(<[bool]>::len)
            .collect();
        assert!(
            matches!(runs[..], [stem, dot] if stem >= 3 * 4 / scale && dot >= 4 / scale),
            "badge needs a separate stem and dot at scale {scale}, observed {runs:?}"
        );
    }
}
