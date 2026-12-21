use super::*;

fn id(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}

#[test]
fn accepts_typed_query_and_rotation_free_relative_position() {
    assert_eq!(
        parse(b"Oa=q,i=55,e=T,U=1,q=2").unwrap(),
        Frame {
            quiet: Some(Quiet::All),
            operation: Operation::Query(
                Query {
                    id: id(55),
                    action: Some(b'T'),
                    stationary: false,
                    virtual_placement: true,
                    compressed: false
                },
                b""
            ),
        },
    );
    let Operation::Place(_, placement) = parse(b"Oa=p,i=91,p=9,r=2,c=4,P=3,Q=7,H=-1,V=3,C=0,z=-2")
        .unwrap()
        .operation
    else {
        panic!("expected a placement")
    };
    assert_eq!(
        placement.anchor,
        Anchor::Relative {
            id: id(3),
            placement: id(7),
            x: -1,
            y: 3
        }
    );
}

#[test]
fn keeps_namespace_actions_and_range_unambiguous() {
    for bytes in [
        &b"Omount;n=0123456789abcdef0123456789abcdef,r=1,c=2"[..],
        b"Oa=t,i=1,I=2;QXJ0",
        b"Oa=t,i=1,i=2;QXJ0",
        b"Oa=t,I=2,q=1;QXJ0",
        b"Om=1,a=t,i=1;QXJ0",
        b"Oa=p,i=1,r=0,c=1",
        b"Oa=p,i=1,r=200,c=401",
        b"Oa=p,i=1,r=1,c=1,Q=17",
        b"Oa=p,i=1,r=1,c=1,orz_vp=1,P=1,Q=1",
        b"Oa=d,d=a,p=17",
    ] {
        assert_eq!(parse(bytes).unwrap_err().code, Code::Invalid, "{bytes:?}");
    }
    assert_eq!(parse(b"Oa=e,i=1;QXJ0").unwrap_err().code, Code::Unsupported);
    let Frame {
        operation: Operation::Place(_, place),
        ..
    } = parse(b"Oa=p,i=1,r=1,c=297,U=1").unwrap()
    else {
        panic!("expected virtual placement")
    };
    assert_eq!(place.anchor, Anchor::Virtual);
    assert_eq!(
        parse(b"Oa=p,i=1,r=1,c=298,U=1").unwrap_err().code,
        Code::Invalid
    );
    assert_eq!(
        parse(b"Oa=p,i=1,r=1,c=1,U=1,X=1").unwrap_err().code,
        Code::Unsupported
    );
    assert_eq!(
        parse(b"Oa=p,i=1,r=1,c=1,z=1").unwrap_err().code,
        Code::Denied
    );
    assert_eq!(
        parse(b"Oa=d,d=p,x=1,y=1").unwrap_err().code,
        Code::Unsupported
    );
}

#[test]
fn chunk_bounds_and_reference_correlation() {
    let mut bytes = b"Oa=t,i=14;".to_vec();
    bytes.extend(std::iter::repeat_n(b'A', MAX_CHUNK));
    assert!(parse(&bytes).is_ok());
    bytes.push(b'A');
    assert_eq!(parse(&bytes).unwrap_err().code, Code::Full);
    assert_eq!(
        parse(b"Om=0,q=2;YQ==").unwrap(),
        Frame {
            operation: Operation::Continue(false, b"YQ=="),
            quiet: Some(Quiet::All)
        }
    );
    let error = parse(b"Oa=t,I=11,q=1;YQ==").unwrap_err();
    assert_eq!(error.reference, Some(Ref::Number(id(11))));
    assert!(error.quiet.allows(false));
    assert!(!error.quiet.allows(true));
    assert_eq!(Code::Busy.ascii(), "EBUSY");
    assert_eq!(Code::NotFound.ascii(), "ENOENT");
    assert_eq!(MAX_APC, MAX_CHUNK + MAX_HEADER + 2);
}

#[test]
fn cursor_movement_is_default_for_normal_placement_only() {
    for (body, wanted) in [
        (&b"Oa=p,i=1,r=1,c=1"[..], Anchor::Cursor { advance: true }),
        (b"Oa=p,i=1,r=1,c=1,C=1", Anchor::Cursor { advance: false }),
        (b"Oa=p,i=1,r=1,c=1,orz_vp=1,C=0", Anchor::Viewport),
    ] {
        let Operation::Place(_, placed) = parse(body).unwrap().operation else {
            panic!("expected a placement");
        };
        assert_eq!(placed.anchor, wanted);
    }
}

#[test]
fn virtual_id_matches_the_placeholder_underline_color_width() {
    let valid = b"Oa=p,i=6,p=16777215,U=1,c=1,r=2";
    let requested = parse(valid).unwrap().operation;
    let Operation::Place(_, placement) = requested else {
        panic!("expected placement")
    };
    assert_eq!(placement.id.unwrap().get(), 0xff_ffff);
    let invalid = b"Oa=p,i=6,p=16777216,U=1,c=1,r=2";
    assert_eq!(parse(invalid).unwrap_err().code, Code::Invalid);
}

#[test]
fn capability_queries_require_a_single_ascii_action_letter() {
    for bad in [
        b"Oa=q,i=55,e=5".as_slice(),
        b"Oa=q,i=55,e=TT",
        "Oa=q,i=55,e=é".as_bytes(),
    ] {
        let reject = parse(bad).unwrap_err();
        assert_eq!(reject.code, Code::Invalid);
        assert_eq!(reject.reference, Some(Ref::Id(id(55))));
    }
}
