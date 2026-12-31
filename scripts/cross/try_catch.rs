//! `objc2-exception-helper` needs one small function in Objective-C, and there
//! is no compiler for that outside a Mac. This is the same function in
//! assembly: it calls `f(context)`, and hands back an Objective-C exception
//! instead of letting it through.
#![no_std]
#![crate_type = "lib"]

core::arch::global_asm!(
    r#"
    .section __TEXT,__text,regular,pure_instructions
    .globl _objc2_exception_helper_0_1_try_catch
    .p2align 2
_objc2_exception_helper_0_1_try_catch:
Lbegin:
    .cfi_startproc
    .cfi_personality 155, ___objc_personality_v0
    .cfi_lsda 16, Ltable
    stp x20, x19, [sp, #-32]!
    stp x29, x30, [sp, #16]
    add x29, sp, #16
    .cfi_def_cfa w29, 16
    .cfi_offset w30, -8
    .cfi_offset w29, -16
    .cfi_offset w19, -24
    .cfi_offset w20, -32
    mov x19, x2
    mov x8, x0
    mov x0, x1
Ltry:
    blr x8
Ltried:
    mov w0, #0
Lout:
    ldp x29, x30, [sp, #16]
    ldp x20, x19, [sp], #32
    ret
Lcatch:
    bl _objc_begin_catch
    bl _objc_retain
    str x0, [x19]
    bl _objc_end_catch
    mov w0, #1
    b Lout
Lend:
    .cfi_endproc

    // Which calls are guarded, and by what: the table of the C++ ABI.
    .section __TEXT,__gcc_except_tab
    .p2align 2
Ltable:
    .byte 255
    .byte 155
    .uleb128 Ltypes-Ltypes_from
Ltypes_from:
    .byte 1
    .uleb128 Lcalls_end-Lcalls
Lcalls:
    .uleb128 Ltry-Lbegin
    .uleb128 Ltried-Ltry
    .uleb128 Lcatch-Lbegin
    .byte 1
    .uleb128 Ltried-Lbegin
    .uleb128 Lend-Ltried
    .byte 0
    .byte 0
Lcalls_end:
    .byte 1
    .byte 0
    .p2align 2
Lany_object:
    .long _OBJC_EHTYPE_id@GOT-Lany_object
Ltypes:
    .p2align 2
    .subsections_via_symbols
"#
);
