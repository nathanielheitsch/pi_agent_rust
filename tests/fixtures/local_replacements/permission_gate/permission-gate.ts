// Local fixture for the headless tool_call tests, not a shell safety policy.
// Recognize only the sample command forms used by the permission-gate cases.
function needsConfirmation(command: string): boolean {
    const [program, argument] = command.trim().split(/\s+/);
    switch (program) {
        case "sudo":
            return true;
        case "rm":
            return ["-r", "-rf", "--recursive"].includes(argument);
        case "chmod":
        case "chown":
            return argument === "777";
        default:
            return false;
    }
}

export default function register(pi) {
    pi.on("tool_call", async ({ toolName, input }, ctx) => {
        if (toolName !== "bash" || !needsConfirmation(input.command)) return;
        if (!ctx.hasUI) {
            return { block: true, reason: "Confirmation required but no UI available" };
        }
        const consent = await ctx.ui.select(input.command, ["Yes", "No"]);
        if (consent !== "Yes") return { block: true, reason: "Blocked by user" };
    });
}