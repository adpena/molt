use melior::{
    Context as MlirContext,
    ir::{
        Attribute, Identifier, Type,
        attribute::{ArrayAttribute, FloatAttribute, IntegerAttribute, StringAttribute},
        r#type::IntegerType,
    },
};
use molt_backend::tir::ops::{AttrDict, AttrValue, TirOp};

pub(super) fn mlir_attributes<'c>(
    ctx: &'c MlirContext,
    op: &TirOp,
) -> Vec<(Identifier<'c>, Attribute<'c>)> {
    let i64_type: Type<'c> = IntegerType::new(ctx, 64).into();
    let i1_type: Type<'c> = IntegerType::new(ctx, 1).into();
    let f64_type = Type::float64(ctx);
    let mut ordered: Vec<_> = op.attrs.iter().collect();
    ordered.sort_by_key(|(name, _)| *name);
    let mut attributes: Vec<_> = ordered
        .into_iter()
        .map(|(name, value)| {
            let value: Attribute<'c> = match value {
                AttrValue::IntRange(range) => ArrayAttribute::new(
                    ctx,
                    &[
                        IntegerAttribute::new(i64_type, range.lo).into(),
                        IntegerAttribute::new(i64_type, range.hi).into(),
                    ],
                )
                .into(),
                AttrValue::Int(value) => IntegerAttribute::new(i64_type, *value).into(),
                AttrValue::Float(value) => FloatAttribute::new(ctx, f64_type, *value).into(),
                AttrValue::Str(value) => StringAttribute::new(ctx, value).into(),
                AttrValue::Bool(value) => IntegerAttribute::new(i1_type, i64::from(*value)).into(),
                AttrValue::Bytes(value) => {
                    let encoded = value
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>();
                    StringAttribute::new(ctx, &encoded).into()
                }
            };
            (Identifier::new(ctx, name), value)
        })
        .collect();
    if let Some(name) = op.name() {
        attributes.push((
            Identifier::new(ctx, "name"),
            StringAttribute::new(ctx, name).into(),
        ));
    }
    let exception_frame = op.exception_frame_metadata();
    if exception_frame != Default::default() {
        let metadata =
            serde_json::to_string(&exception_frame).expect("serialize exception/frame metadata");
        attributes.push((
            Identifier::new(ctx, "exception_frame"),
            StringAttribute::new(ctx, &metadata).into(),
        ));
    }
    if op.has_routing() {
        let routing = serde_json::to_string(op.routing()).expect("serialize typed routing");
        attributes.push((
            Identifier::new(ctx, "routing"),
            StringAttribute::new(ctx, &routing).into(),
        ));
    }
    if !op.flags().is_empty() {
        let flags = u64::from(op.flags()) as i64;
        attributes.push((
            Identifier::new(ctx, "flags"),
            IntegerAttribute::new(i64_type, flags).into(),
        ));
    }
    if op.has_definition_facts() {
        let facts =
            serde_json::to_string(op.definition_facts()).expect("serialize definition facts");
        attributes.push((
            Identifier::new(ctx, "definition_facts"),
            StringAttribute::new(ctx, &facts).into(),
        ));
    }
    attributes
}

pub(super) fn extract_int_attr(attrs: &AttrDict, key: &str) -> Option<i64> {
    match attrs.get(key)? {
        AttrValue::Int(v) => Some(*v),
        _ => None,
    }
}

pub(super) fn extract_float_attr(attrs: &AttrDict, key: &str) -> Option<f64> {
    match attrs.get(key)? {
        AttrValue::Float(v) => Some(*v),
        _ => None,
    }
}

pub(super) fn extract_bool_attr(attrs: &AttrDict, key: &str) -> Option<bool> {
    match attrs.get(key)? {
        AttrValue::Bool(v) => Some(*v),
        _ => None,
    }
}
