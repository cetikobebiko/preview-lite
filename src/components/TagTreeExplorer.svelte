<script>
  import TagTreeExplorer from "./TagTreeExplorer.svelte";

  let { node, isRoot = false, level = 0, onnodeSelected } = $props();
  let isExpanded = $state(true);

  function selectNode() {
    onnodeSelected?.(node);
  }
</script>

<div class="tag-tree-node select-none" style:margin-left={isRoot ? "0" : "16px"}>
  <div class="flex items-center py-1 px-2 rounded hover:bg-muted/70 transition-colors border border-transparent">
    {#if node.children?.length > 0}
      <button
        type="button"
        class="w-4 h-4 mr-1 shrink-0 text-muted-foreground hover:text-foreground"
        onclick={() => { isExpanded = !isExpanded; }}
        aria-expanded={isExpanded}
        aria-label={isExpanded ? "Collapse node" : "Expand node"}
      >
        {isExpanded ? "▼" : "▶"}
      </button>
    {:else}
      <span class="w-4 h-4 mr-1 shrink-0"></span>
    {/if}
    <button
      type="button"
      class="flex min-w-0 flex-1 items-center text-left cursor-pointer rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      onclick={selectNode}
    >
      <span class="px-1.5 py-0.5 text-xs font-mono rounded bg-primary/15 text-primary mr-2 border border-primary/30">
        {node.rawType ?? node.kind}
      </span>
      <span class="text-sm text-foreground truncate flex-1">
        {#if Number.isSafeInteger(node.pageIndex)}<span class="text-muted-foreground font-mono text-xs mr-1">p.{node.pageIndex + 1}</span>{/if}
        {#if Number.isSafeInteger(node.mcid)}<span class="text-muted-foreground font-mono text-xs mr-1">MCID {node.mcid}</span>{/if}
        {#if node.altTextPreview}<span class="text-emerald-700 dark:text-emerald-300 italic text-xs mr-1">Alt: {node.altTextPreview}</span>{/if}
        {#if node.languagePreview}<span class="text-warning-foreground text-xs mr-1">[{node.languagePreview}]</span>{/if}
        {#if node.findings?.length > 0}<span class="text-warning-foreground text-xs mr-1">({node.findings.length} finding{node.findings.length === 1 ? "" : "s"})</span>{/if}
        <span class="text-muted-foreground text-xs">#{node.id}</span>
      </span>
    </button>
  </div>

  {#if isExpanded && node.children?.length > 0}
    <div class="border-l border-border ml-2">
      {#each node.children as child (child.id)}
        <TagTreeExplorer node={child} level={level + 1} {onnodeSelected} />
      {/each}
    </div>
  {/if}
</div>

<style>
  .tag-tree-node { position: relative; }
</style>
