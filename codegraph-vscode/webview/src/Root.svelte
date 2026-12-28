<script lang="ts">
  import { SvelteFlowProvider } from '@xyflow/svelte';
  import App from './App.svelte';
</script>

<!-- App calls useSvelteFlow(), which only works below a provider. -->
<SvelteFlowProvider>
  <App />
</SvelteFlowProvider>
