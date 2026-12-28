
<script lang="ts">
  import { onMount } from 'svelte';
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { Button } from '#lib/components/ui/button/index.js';
  import { Input } from '#lib/components/ui/input/index.js';
  import { Label } from '#lib/components/ui/label/index.js';
  import { Textarea } from '#lib/components/ui/textarea/index.js';
  import { apiGet, apiPost, apiPut } from '#lib/api/client.ts';

  interface WebhookEndpoint {
    id: string;
    url: string;
    description: string | null;
    headers: Record<string, string>;
  }

  const isEdit = $derived(!!page.params.id);
  const endpointId = $derived(page.params.id);

  let url = $state('');
  let description = $state('');
  let headersJson = $state('{}');
  let saving = $state(false);
  let error = $state<string | null>(null);
  // Issue #1080: the endpoint's HMAC secret, shown once after create.
  let created = $state<{ id: string; secret: string | null } | null>(null);
  let copied = $state(false);

  async function copySecret() {
    if (!created?.secret) return;
    await navigator.clipboard.writeText(created.secret);
    copied = true;
  }

  onMount(() => {
    if (isEdit) {
      loadEndpoint();
    }
  });

  async function loadEndpoint() {
    try {
      const ep = await apiGet<WebhookEndpoint>(`/webhooks/webhook-endpoints/${endpointId}`);
      url = ep.url;
      description = ep.description ?? '';
      headersJson = JSON.stringify(ep.headers, null, 2);
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to load endpoint';
    }
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    saving = true;
    error = null;
    try {
      let headers: Record<string, string> = {};
      try {
        headers = JSON.parse(headersJson);
      } catch {
        throw new Error('Invalid JSON in headers');
      }

      const body = { url, description: description || null, headers };
      const result = isEdit
        ? await apiPut<any>(`/webhooks/webhook-endpoints/${endpointId}`, body)
        : await apiPost<any>('/webhooks/webhook-endpoints', body);

      if (!result?.id) {
        throw new Error('Server returned invalid response');
      }

      if (!isEdit && result.secret) {
        created = { id: result.id, secret: result.secret };
        return;
      }
      await goto(`/settings/webhooks/${result.id}`);
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to save';
    } finally {
      saving = false;
    }
  }
</script>

<div class="space-y-6 p-6 max-w-2xl">
  <div>
    <h2 class="text-2xl font-bold tracking-tight">{isEdit ? 'Edit Webhook' : 'New Webhook'}</h2>
    <p class="text-muted-foreground">
      {isEdit ? 'Update the webhook endpoint configuration.' : 'Create a new webhook endpoint to receive event notifications.'}
    </p>
  </div>

  {#if error}
    <div class="rounded-md bg-destructive/10 p-3 text-sm text-destructive">{error}</div>
  {/if}

  {#if created}
    <div class="space-y-3 rounded-md border p-4" data-testid="webhook-secret-panel">
      <p class="text-sm font-medium">Signing secret</p>
      <p class="text-sm text-muted-foreground">
        Deliveries carry <code>X-Webhook-Signature: sha256=&lt;HMAC-SHA256(secret, body)&gt;</code>.
        Copy the secret now — it will not be shown again.
      </p>
      <div class="flex gap-2">
        <Input readonly value={created.secret} class="font-mono text-xs" data-testid="webhook-secret-value" />
        <Button variant="outline" onclick={copySecret} data-testid="webhook-secret-copy">{copied ? 'Copied' : 'Copy'}</Button>
      </div>
      <Button href="/settings/webhooks/{created.id}" data-testid="webhook-secret-continue">Continue to endpoint</Button>
    </div>
  {:else}
  <form class="space-y-4">
    <div class="space-y-2">
      <Label for="url">URL</Label>
      <Input id="url" type="url" bind:value={url} placeholder="https://example.com/webhooks" required />
    </div>

    <div class="space-y-2">
      <Label for="description">Description (optional)</Label>
      <Input id="description" bind:value={description} placeholder="My webhook endpoint" />
    </div>

    <div class="space-y-2">
      <Label for="headers">Custom Headers (JSON, optional)</Label>
      <Textarea id="headers" bind:value={headersJson} rows={4} class="font-mono text-xs" />
    </div>

    <div class="flex gap-3">
      <Button disabled={!url || saving} onclick={handleSubmit} data-testid="webhook-endpoint-submit-btn">
        {saving ? 'Saving...' : isEdit ? 'Update' : 'Create'}
      </Button>
      <Button variant="outline" href="/settings/webhooks">Cancel</Button>
    </div>
  </form>
  {/if}
</div>

