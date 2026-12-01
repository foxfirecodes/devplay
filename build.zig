const std = @import("std");

const Platform = enum {
    @"linux-x86_64",
    @"linux-aarch64",
    @"macos-x86_64",
    @"macos-aarch64",

    fn rustTriple(platform: Platform) []const u8 {
        return switch (platform) {
            .@"linux-x86_64" => "x86_64-unknown-linux-gnu",
            .@"linux-aarch64" => "aarch64-unknown-linux-gnu",
            .@"macos-x86_64" => "x86_64-apple-darwin",
            .@"macos-aarch64" => "aarch64-apple-darwin",
        };
    }
};

pub fn build(b: *std.Build) void {
    const selected = b.option(Platform, "platform", "Build only this platform (default: all)");
    const target_dir = "target/zig";
    const cargo = b.addSystemCommand(&.{ "cargo", "zigbuild", "--locked", "--release", "--bin", "dp", "--target-dir" });
    cargo.addArg(b.pathFromRoot(target_dir));
    cargo.setCwd(b.path("."));
    cargo.setEnvironmentVariable("CARGO_ZIGBUILD_ZIG_COMMAND", b.graph.zig_exe);
    cargo.setEnvironmentVariable("CARGO_ZIGBUILD_ZIG_COMMAND_ARGS", "");

    for (std.enums.values(Platform)) |platform| {
        if (selected != null and selected.? != platform) continue;

        const triple = platform.rustTriple();
        cargo.addArgs(&.{ "--target", triple });
        const executable = b.path(b.fmt("{s}/{s}/release/dp", .{ target_dir, triple }));
        const output = b.fmt("{s}/dp", .{@tagName(platform)});
        const install = b.addInstallFileWithDir(executable, .prefix, output);
        install.step.dependOn(&cargo.step);
        b.getInstallStep().dependOn(&install.step);
    }
}
