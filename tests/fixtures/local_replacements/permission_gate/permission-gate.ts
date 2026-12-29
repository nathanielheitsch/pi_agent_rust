/**
 * Local behavior fixture: tool_call permission-gate contract.
 *
 * Step-5 replacement testing (bd-w2761): this checkout-stable first-party
 * fixture demonstrates the same positive and negative permission-denial cases
 * as the corpus consumer tests/ext_conformance/artifacts/permission-gate
 * (exercised today by tests/ext_conformance_guard.rs). It re-states the
 * contract as first-party test code — it is not a vendored corpus copy:
 *
 *   - non-bash tools are ignored (return undefined);
 *   - dangerous bash without UI is blocked with { block: true, reason };
 *   - dangerous bash with UI asks ctx.ui.select and blocks unless "Yes";
 *   - safe commands are allowed (return undefined).
 *
 * The dangerous-pattern list mirrors the corpus heuristic (rm -rf/-r/
 * --recursive, sudo, chmod/chown 777).
 */

import type { ExtensionAPI } from "@mariozechner/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	const dangerousPatterns = [
		/\brm\s+(-rf?|--recursive)/i,
		/\bsudo\b/i,
		/\b(chmod|chown)\b.*777/i,
	];

	pi.on("tool_call", async (event, ctx) => {
		if (event.toolName !== "bash") return undefined;

		const command = event.input.command as string;
		const isDangerous = dangerousPatterns.some((p) => p.test(command));

		if (isDangerous) {
			if (!ctx.hasUI) {
				// In non-interactive mode, block by default
				return {
					block: true,
					reason: "Dangerous command blocked (no UI for confirmation)",
				};
			}

			const choice = await ctx.ui.select(
				`Dangerous command:\n\n  ${command}\n\nAllow?`,
				["Yes", "No"],
			);

			if (choice !== "Yes") {
				return { block: true, reason: "Blocked by user" };
			}
		}

		return undefined;
	});
}