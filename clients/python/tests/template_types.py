"""Compile the public template constructor with every supported boot mode."""

from nanovm import RootfsKind, Template

kinds: tuple[RootfsKind, ...] = ("block", "initramfs", "initramfs+fork-hook")
templates: list[Template] = [
    Template(
        name="demo",
        description="",
        visibility="org",
        kernel="kernel",
        rootfs="rootfs",
        rootfs_kind=kind,
        cmdline="",
    )
    for kind in kinds
]
