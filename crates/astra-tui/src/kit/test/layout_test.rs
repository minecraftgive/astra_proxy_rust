use super::*;
#[test]
fn rows_and_hits_use_actual_offsets_and_full_rows() {
    let rows = RenderedRows::fixed(Rect::new(2, 3, 20, 5), 7, 10, 2);
    assert_eq!(rows.visible_capacity, 2);
    assert_eq!(
        rows.rows[1],
        RowGeometry {
            index: 8,
            area: Rect::new(2, 5, 20, 2)
        }
    );
    let mut hits = HitMap::default();
    hits.bind_rows(&rows, |index| index);
    assert_eq!(hits.hit(2, 6), Some(&8));
    assert_eq!(hits.hit(2, 7), None);
    hits.insert(Rect::new(2, 3, 4, 1), 99);
    assert_eq!(hits.hit(2, 3), Some(&99));
    hits.clear();
    assert!(hits.hit(2, 3).is_none());
    assert_eq!(
        RenderedRows::fixed(Rect::new(0, 0, 0, 10), 0, 10, 1).visible_capacity,
        0
    );
}

#[test]
fn breakpoints_match_exact_thresholds() {
    assert_eq!(Width::of(0), Width::Narrow);
    assert_eq!(Width::of(79), Width::Narrow);
    assert_eq!(Width::of(80), Width::Medium);
    assert_eq!(Width::of(119), Width::Medium);
    assert_eq!(Width::of(120), Width::Wide);
    assert!(Width::Narrow < Width::Medium && Width::Medium < Width::Wide);

    assert_eq!(Height::of(0), Height::Short);
    assert_eq!(Height::of(23), Height::Short);
    assert_eq!(Height::of(24), Height::Regular);
    assert_eq!(Height::of(35), Height::Regular);
    assert_eq!(Height::of(36), Height::Tall);
    assert!(Height::Short < Height::Regular && Height::Regular < Height::Tall);
}

#[test]
fn popup_stays_within_area_and_respects_anchors() {
    for anchor in [Anchor::Center, Anchor::UpperThird] {
        for (x, y, w, h) in [
            (0, 0, 0, 0),
            (0, 0, 1, 1),
            (0, 0, 2, 2),
            (0, 0, 3, 3),
            (0, 0, 20, 6),
            (0, 0, 70, 24),
            (0, 0, 80, 24),
            (0, 0, 120, 36),
            (5, 3, 140, 40),
        ] {
            let area = Rect::new(x, y, w, h);
            for (cw, ch) in [(0, 0), (10, 2), (40, 10), (120, 40)] {
                let rect = popup(area, cw, ch, anchor);
                assert!(rect.x >= area.x && rect.y >= area.y);
                assert!(rect.right() <= area.right() && rect.bottom() <= area.bottom());
                if h >= 3 {
                    assert!(rect.height <= h - 2);
                }
            }
        }
    }

    let area = Rect::new(0, 0, 80, 24);
    let tall_upper = popup(area, 60, 30, Anchor::UpperThird);
    assert_eq!(tall_upper.width, 64);
    assert_eq!(tall_upper.height, 22);
    assert!(tall_upper.y >= 1 && tall_upper.bottom() <= 23);

    let big = Rect::new(0, 0, 120, 36);
    let centered = popup(big, 40, 10, Anchor::Center);
    let upper = popup(big, 40, 10, Anchor::UpperThird);
    assert_eq!(centered.width, 44);
    assert_eq!(centered.height, 12);
    assert!(upper.y < centered.y);

    // Width clamp bounds [28, 76]
    assert_eq!(popup(big, 4, 4, Anchor::Center).width, 28);
    assert_eq!(popup(big, 200, 4, Anchor::Center).width, 76);
}
