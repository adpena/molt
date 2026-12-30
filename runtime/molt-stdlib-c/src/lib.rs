//! The build script's archive, `libmolt_stdlib_c.a`, is this crate's product.
//! It holds one object for each pinned module. A program links the objects
//! whose `PyInit` its module registry names, so no Rust code refers to them.
#![no_std]
