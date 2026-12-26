use laztty_geometry::{
    EdgeRect, ExtentRect, WheelCurve, clip_cell_span, corner_safe_radius, facing_padding,
    separated_padding,
};
use proptest::prelude::*;
use std::time::{Duration, Instant};

#[test]
fn empty_or_extreme_edges() {
    assert_eq!(clip_cell_span(i32::MAX, 1, 8, 80), None);
    assert_eq!(clip_cell_span(-3, 1, 8, 4), Some(0..4));
    assert_eq!(separated_padding(0, &[], &[]), [0; 4]);
    assert_eq!(
        facing_padding(EdgeRect::default(), &[], 9, 0, [u32::MAX; 2]),
        [9; 4]
    );
    let near = EdgeRect {
        bottom: 1,
        ..EdgeRect::default()
    };
    let far = EdgeRect {
        left: u32::MAX,
        right: u32::MAX,
        ..near
    };
    assert_eq!(
        facing_padding(far, &[near], 0, 0, [u32::MAX; 2])[0],
        1 << 31
    );
}

#[test]
fn invalid_wheel_distance_finishes_without_a_frame() {
    let now = Instant::now();
    let interval = Duration::from_millis(16);
    for distance in [0., -0., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut curve = WheelCurve::new(distance, None);
        assert_eq!(curve.step(now, interval), 0.);
        assert!(!curve.presented(now, interval));
        assert_eq!(curve.remaining(), 0.);
        assert_eq!(curve.deadline, None);
    }
}

proptest! {
    #[test]
    fn extent_and_edge_order_is_stable(packed in any::<[u32; 4]>()) {
        let [x, y, width, height] = packed;
        let rect = ExtentRect::from_xywh(packed);
        prop_assert_eq!(rect.as_array(), packed);
        let end = |a: u32, b: u32| u32::try_from(u64::from(a) + u64::from(b)).unwrap_or(u32::MAX);
        prop_assert_eq!(rect.to_edges().as_array(), [x, y, end(x, width), end(y, height)]);
    }

    #[test]
    fn radius_is_finite(outer in any::<[u32;4]>(), content in any::<[u32;4]>()) {
        let outer = outer.map(f32::from_bits);
        let content = content.map(f32::from_bits);
        let r = corner_safe_radius(outer,content);
        prop_assert!(r.is_finite() && r >= 0.);
        if outer.into_iter().chain(content).any(|v| !v.is_finite()) {
            prop_assert_eq!(r,0.);
        }
    }

    #[test]
    fn radius_contains_corner_and_grows_with_padding(x in 0..65536u32,y in 0..65536u32) {
        let radius = |x: f32,y: f32| corner_safe_radius([-x,-y,x,y],[0.;4]);
        let (x,y)=(x as f32,y as f32);
        let r=radius(x,y);
        prop_assert!(radius(x+1.,y+1.)>=r);
        prop_assert!((r-x).hypot(r-y) <= r + r*f32::EPSILON*2.);
    }

    #[test]
    fn curve_settles_after_retarget(bits in any::<u64>(), next in -10000i32..=10000) {
        let distance=f64::from_bits(bits);
        let interval=Duration::from_millis(16);
        let now=Instant::now();
        let mut first=WheelCurve::new(distance,None);
        let step=first.step(now,interval);
        if !distance.is_finite() || distance==0. {
            prop_assert_eq!(step,0.);
            prop_assert!(!first.presented(now,interval));
        } else {
            prop_assert!(step.is_finite() && (step==0. || step.is_sign_positive()==distance.is_sign_positive()));
            first.presented(now,interval);
        }
        let mut curve=WheelCurve::new(f64::from(next),Some(&first));
        for frame in 0..64 {
            let time=now+interval*frame;
            let step=curve.step(time,interval);
            prop_assert!(step.is_finite() && step*f64::from(next)>=0.);
            if !curve.presented(time,interval) {break}
        }
        prop_assert_eq!(curve.remaining(),0.);
        prop_assert!(curve.deadline.is_none());
    }
}
