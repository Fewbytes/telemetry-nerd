// The code run a reference chip is hovering, so the sidebar's run list can show its row even
// when it is past the list's fold (CodeRuns.svelte). DOM-free: importable in vitest.

export const codeReveal = $state<{ hovered: string | null }>({ hovered: null });
