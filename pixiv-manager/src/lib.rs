// The wgpu resource graph (BindGroup → hub → registry) is deep; trait
// solving for the shader widget's Pipeline: MaybeSync needs the headroom.
#![recursion_limit = "256"]

pub mod app;
pub mod bilibili;
pub mod cli;
pub mod core;
pub mod frame;
pub mod image;
pub mod intelligence;
pub mod io;
pub mod library;
pub mod media;
pub mod onboarding_server;
pub mod platform;
#[cfg(feature = "profiling")]
pub mod profiling;
pub mod search;
pub mod source;
pub mod twitter;
pub mod update;
pub mod viewer_tools;

#[cfg(feature = "test-util")]
pub mod test_util;

#[cfg(feature = "profiling")]
#[global_allocator]
static GLOBAL: profiling::memory::TaggedAllocator = profiling::memory::TaggedAllocator;
