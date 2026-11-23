# Pure offline Starlark rule with zero external prelude dependencies.

def _smoke_cmd_impl(ctx: AnalysisContext) -> list[Provider]:
    out = ctx.actions.declare_output(ctx.attrs.out)
    cmd = cmd_args(
        ["/bin/sh", "-c", ctx.attrs.cmd, "--", out.as_output()],
    )
    ctx.actions.run(cmd, category = "smoke_cmd")
    return [DefaultInfo(default_output = out)]

smoke_cmd = rule(
    impl = _smoke_cmd_impl,
    attrs = {
        "cmd": attrs.string(),
        "out": attrs.string(),
    },
)
