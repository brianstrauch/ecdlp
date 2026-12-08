use crate::math::{Walk, BITS, GROUP, P, U80};
use metal::*;
use objc::{runtime::Sel, Message};
use std::{mem::size_of, slice};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    pub order: U80,
    pub rounds: u32,
    pub dp_bits: u32,
    pub walk_count: u32,
    pub max_age: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct CycleState {
    pub minimum: U80,
    pub count: u32,
    pub valid: u32,
    pub double_next: u32,
    pub escapes: u32,
}
pub struct Gpu {
    device: Device,
    queue: CommandQueue,
    library: Library,
    pipeline: ComputePipelineState,
    group: u64,
}
impl Gpu {
    pub fn new() -> Result<Self, String> {
        Self::with_group(GROUP)
    }
    pub fn with_group(group: u64) -> Result<Self, String> {
        if !group.is_power_of_two() || !(32..=1024).contains(&group) {
            return Err("Threadgroup size must be a power of two in 32..=1024".into());
        }
        let device = Device::system_default().ok_or("No Metal GPU available")?;
        let options = CompileOptions::new();
        let field = if BITS >= 80 {
            include_str!("field_wide.metal")
        } else {
            include_str!("field_small.metal")
        };
        let mut prefix = format!(
            "#define WALK_BATCH 1\n#define GROUP_SIZE {group}\n#define FIELD_BITS {BITS}\n#define STORAGE_BITS {}\n",
            crate::math::STORAGE_BITS
        );
        if BITS <= 64 {
            let c = ((1u128 << BITS) - P) as u32;
            let mut inverse = c;
            for _ in 0..5 {
                inverse = inverse.wrapping_mul(2u32.wrapping_sub(c.wrapping_mul(inverse)));
            }
            prefix.push_str(&format!(
                "#define FIELD_C {c}u\n#define DIV_BITS {}u\n#define C_INVERSE {inverse}u\n",
                (BITS - 32).min(20)
            ));
        }
        let source =
            prefix + &include_str!("solver.metal").replace("/* FIELD32_IMPLEMENTATION */", field);
        let library = device.new_library_with_source(&source, &options)?;
        let function = library.get_function("walk_batch", None)?;
        let pipeline = device.new_compute_pipeline_state_with_function(&function)?;
        if group > pipeline.max_total_threads_per_threadgroup()
            || group % pipeline.thread_execution_width() != 0
        {
            return Err("GPU does not support the configured threadgroup size".into());
        }
        eprintln!(
            "GPU: {}; group {group}; shared bytes {}",
            device.name(),
            pipeline.static_threadgroup_memory_length()
        );
        let queue = device.new_command_queue();
        Ok(Self {
            device,
            queue,
            library,
            pipeline,
            group,
        })
    }
    pub fn buffer<T: Copy>(&self, values: &[T]) -> Buffer {
        assert!(!values.is_empty());
        self.device.new_buffer_with_data(
            values.as_ptr().cast(),
            std::mem::size_of_val(values) as u64,
            MTLResourceOptions::StorageModeShared,
        )
    }
    pub fn read<T: Copy>(&self, buffer: &Buffer, count: usize) -> Vec<T> {
        assert!(size_of::<T>() * count <= buffer.length() as usize);
        unsafe { slice::from_raw_parts(buffer.contents().cast::<T>(), count).to_vec() }
    }
    pub fn write<T: Copy>(&self, buffer: &Buffer, values: &[T]) {
        assert!(std::mem::size_of_val(values) <= buffer.length() as usize);
        unsafe {
            std::ptr::copy_nonoverlapping(
                values.as_ptr(),
                buffer.contents().cast::<T>(),
                values.len(),
            );
        }
    }
    pub fn step(
        &self,
        states: &Buffer,
        table: &Buffer,
        cfg: Config,
        cycles: &Buffer,
    ) -> Result<f64, String> {
        objc::rc::autoreleasepool(|| {
            let command = self.queue.new_command_buffer();
            let encoder = command.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&self.pipeline);
            encoder.set_buffer(0, Some(states), 0);
            encoder.set_buffer(1, Some(table), 0);
            encoder.set_buffer(3, Some(cycles), 0);
            encoder.set_bytes(
                2,
                size_of::<Config>() as u64,
                (&cfg as *const Config).cast(),
            );
            let threads = (cfg.walk_count as u64).div_ceil(self.group) * self.group;
            encoder.dispatch_threads(MTLSize::new(threads, 1, 1), MTLSize::new(self.group, 1, 1));
            encoder.end_encoding();
            command.commit();
            command.wait_until_completed();
            if command.status() != MTLCommandBufferStatus::Completed {
                return Err(format!("Metal command failed: {:?}", command.status()));
            }
            let start: f64 = unsafe { command.send_message(Sel::register("GPUStartTime"), ()) }
                .map_err(|e| e.to_string())?;
            let end: f64 = unsafe { command.send_message(Sel::register("GPUEndTime"), ()) }
                .map_err(|e| e.to_string())?;
            Ok((end - start).max(0.0))
        })
    }
    pub fn arithmetic(&self, items: &mut [Arithmetic]) -> Result<(), String> {
        let buffer = self.buffer(items);
        let function = self.library.get_function("arithmetic_test", None)?;
        let pipeline = self
            .device
            .new_compute_pipeline_state_with_function(&function)?;
        let command = self.queue.new_command_buffer();
        let encoder = command.new_compute_command_encoder();
        encoder.set_compute_pipeline_state(&pipeline);
        encoder.set_buffer(0, Some(&buffer), 0);
        encoder.dispatch_threads(
            MTLSize::new(items.len() as u64, 1, 1),
            MTLSize::new(pipeline.thread_execution_width(), 1, 1),
        );
        encoder.end_encoding();
        command.commit();
        command.wait_until_completed();
        if command.status() != MTLCommandBufferStatus::Completed {
            return Err("Arithmetic kernel failed".into());
        }
        items.copy_from_slice(&self.read::<Arithmetic>(&buffer, items.len()));
        Ok(())
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Arithmetic {
    pub a: U80,
    pub b: U80,
    pub product: U80,
    pub quotient: U80,
    pub sum: U80,
    pub difference: U80,
    pub double_difference: U80,
    pub scalar_sum: U80,
}
const _: () = assert!(
    size_of::<Walk>() == 80
        && size_of::<Config>() == 32
        && size_of::<Arithmetic>() == 128
        && size_of::<CycleState>() == 32
);
