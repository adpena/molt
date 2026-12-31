use super::*;
use crate::tir::op_kinds_generated::ExceptionEdgeKind;

const IDENTITY: [u8; IDENTITY_BYTES] = [7; IDENTITY_BYTES];

fn at(mut op: OpIR, line: i64) -> OpIR {
    set_position(&mut op, [line as u32, 4, 9]);
    op
}

/// Rows that have each column, and rows that only look like a column.
fn module() -> LibraryModule {
    let value = |kind, value| {
        let mut op = OpIR::new(kind);
        op.value = Some(value);
        op
    };
    let text = |out: &str, text: &str| {
        let mut op = OpIR::new(OpKind::ConstStr);
        op.out = Some(out.to_owned());
        op.s_value = Some(text.to_owned());
        op
    };
    let mut wide = value(OpKind::Const, i64::MIN);
    wide.out = Some("wide".to_owned());
    wide.type_hint = Some("int".to_owned());
    let mut empty = OpIR::new(OpKind::TupleNew);
    empty.args = Some(Vec::new());
    empty.out = Some("empty".to_owned());
    let mut pair = OpIR::new(OpKind::TupleNew);
    pair.args = Some(vec!["wide".to_owned(), "name".to_owned()]);
    pair.out = Some("pair".to_owned());
    let mut located = value(OpKind::CheckException, 3);
    located.exception_edge = Some(ExceptionEdgeKind::Unwind);
    let ops = vec![
        // A location, an operation and its check: one row.
        location_operation(1, [5, 4, 9]),
        at(text("name", "n"), 5),
        check_operation([3, 5]),
        // A location of another place than the operation after it.
        location_operation(2, [6, 4, 9]),
        at(wide, 7),
        // A check that is not of the operation before it, and one after it.
        located,
        check_operation([3, NONE]),
        empty,
        pair,
        value(OpKind::Label, 3),
        OpIR::new(OpKind::RetVoid),
    ];
    let function = FunctionIR {
        name: "py.m.f".to_owned(),
        module: Some("m".to_owned()),
        ops,
        ..FunctionIR::default()
    };
    LibraryModule {
        symbol: "pyinit.m".to_owned(),
        globals: vec!["f".to_owned()],
        bodies: CompilerBodies::admit(vec![function]).unwrap(),
    }
}

/// `module` compares each body with what it reads back, so a complete file has
/// every operation. A reader takes no file of another step and no part of one.
#[test]
fn a_library_file_has_each_operation_and_only_its_own_reader() {
    let mut writer = LibraryWriter::default();
    writer.module("m", "/lib/m.py", false, &module()).unwrap();
    let mut file = Vec::new();
    let size = writer.finish(&IDENTITY, &mut file).unwrap();
    assert_eq!(
        (size.operations, size.rows, size.bytes),
        (11, 9, file.len())
    );

    let library = Library::open(file.as_slice(), &IDENTITY).unwrap();
    let read = library.module("m", "/lib/m.py", false).unwrap().unwrap();
    assert_eq!(
        read.bodies.functions[0].ops,
        module().bodies.functions[0].ops
    );
    assert!(library.module("n", "/lib/n.py", false).unwrap().is_none());
    assert!(library.module("m", "/other/m.py", false).is_err());
    assert!(library.module("m", "/lib/m.py", true).is_err());

    assert!(Library::open(file.as_slice(), &[8; IDENTITY_BYTES]).is_err());
    for length in [0, HEADER_BYTES - 1, HEADER_BYTES, file.len() - 1] {
        assert!(Library::open(&file[..length], &IDENTITY).is_err());
    }
}
