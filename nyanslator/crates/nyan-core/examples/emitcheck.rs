//! Developer tool: translates single instruction words and leaves the x86
//! code in NYAN_DUMP (one file per word). `emitcheck <hex word>...`
fn main() {
    for a in std::env::args().skip(1) {
        let w = u32::from_str_radix(&a, 16).unwrap();
        let code: Vec<u32> = vec![w, 0xd4000001]; // the word, then svc #0
        let mut cpu = nyan_core::interp::Cpu::default();
        cpu.pc = code.as_ptr() as u64;
        cpu.sp = 0x1000_0000;
        let mut jit = nyan_core::jit::Jit::with_capacity(1 << 20);
        let stop = unsafe { jit.run(&mut cpu) };
        let how = if jit.stats.helper_insns > 0 { "interpreter" } else { "native" };
        println!("{w:08x}: {stop:?}, {how}");
    }
}
