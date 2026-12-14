
<script lang="ts">
  import { onMount } from 'svelte';
  import { page } from '$app/state';
  import * as Card from '#lib/components/ui/card/index.js';
  import { Badge } from '#lib/components/ui/badge/index.js';
  import { Button } from '#lib/components/ui/button/index.js';
  import { Input } from '#lib/components/ui/input/index.js';
  import { apiGet, apiPut, apiPost, apiDelete } from '#lib/api/client.ts';

  interface WebhookEndpoint {
    id: string;
    url: string;
    description: string | null;
    headers: Record<string, string>;
    is_active: boolean;
    created_at: string;
    updated_at: string;
  }

  interface Subscription {
    id: string;
    endpoint_id: string;
    event_domain: string;
    event_entity: string | null;
    event_type: string | null;
    filter: Record<string, unknown>;
    is_active: boolean;
    created_at: string;
  }

  interface Delivery {
    id: string;
    endpoint_id: string;
    subscription_id: string;
    response_status: number | null;
    response_body: string | null;
    attempt: number;
    delivered_at: string | null;
    next_retry_at: string | null;
    created_at: string;
  }

  let endpoint = $state<WebhookEndpoint | null>(null);
  let subscriptions = $state<Subscription[]>([]);
  let deliveries = $state<Delivery[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);

  const endpointId = $derived(page.params.id);

  onMount(() => {
    loadData();
  });

  async function loadData() {
    loading = true;
    error = null;
    try {
      const [ep, subs, dels] = await Promise.all([
        apiGet<WebhookEndpoint>(`/webhooks/webhook-endpoints/${endpointId}`),
        apiGet<Subscription[]>(`/webhooks/webhook-endpoints/${endpointId}/subscriptions`),
        apiGet<Delivery[]>(`/webhooks/webhook-endpoints/${endpointId}/deliveries`),
      ]);
      endpoint = ep;
      subscriptions = subs;
      deliveries = dels;
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to load data';
    } finally {
      loading = false;
    }
  }

  async function toggleActive() {
    if (!endpoint) return;
    try {
      endpoint = await apiPut<any>(`/webhooks/webhook-endpoints/${endpointId}`, { is_active: !endpoint.is_active });
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to toggle status';
    }
  }

  async function rotateSecret() {
    if (!confirm('Rotate the HMAC secret? Existing integrations using the old secret will stop working.')) return;
    try {
      const data = await apiPost<any>(`/webhooks/webhook-endpoints/${endpointId}/rotate-secret`, {});
      revealedSecret = data.secret;
      copied = false;
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to rotate secret';
    }
  }

  async function deleteSubscription(id: string) {
    if (!confirm('Remove this subscription?')) return;
    try {
      await apiDelete(`/webhooks/webhook-subscriptions/${id}`);
      subscriptions = subscriptions.filter((s) => s.id !== id);
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to delete subscription';
    }
  }

  // Issue #1080: a rotated secret is shown once, in the page.
  let revealedSecret = $state<string | null>(null);
  let copied = $state(false);
  let subDomain = $state('');
  let subEntity = $state('');
  let subEventType = $state('');
  let subscribing = $state(false);

  async function copySecret() {
    if (!revealedSecret) return;
    await navigator.clipboard.writeText(revealedSecret);
    copied = true;
  }

  async function handleSubscribe(e: Event) {
    e.preventDefault();
    subscribing = true;
    error = null;
    try {
      const sub = await apiPost<Subscription>(`/webhooks/webhook-endpoints/${endpointId}/subscriptions`, {
        event_domain: subDomain,
        event_entity: subEntity || null,
        event_type: subEventType || null
      });
      subscriptions = [...subscriptions, sub];
      subEntity = '';
      subEventType = '';
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to subscribe';
    } finally {
      subscribing = false;
    }
  }

  async function handleRetry(deliveryId: string) {
    error = null;
    try {
      await apiPost(`/webhooks/webhook-endpoints/${endpointId}/deliveries/${deliveryId}/retry`, {});
      await loadData();
    } catch (e) {
      error = e instanceof Error ? e.message : 'Failed to retry delivery';
    }
  }

  // A delivery is Failed only once an attempt recorded a response (a status
  // or a transport error); dispatched-but-unsent is Pending (issue #1080).
  function isFailed(delivery: Delivery) {
    return !delivery.delivered_at && (delivery.response_status !== null || !!delivery.response_body);
  }

  function statusBadge(delivery: Delivery) {
    if (delivery.delivered_at) return { label: 'Delivered', variant: 'default', class: 'bg-green-100 text-green-800' };
    if (isFailed(delivery)) return { label: `Failed (attempt ${delivery.attempt})`, variant: 'destructive', class: '' };
    return { label: `Pending (attempt ${delivery.attempt})`, variant: 'outline', class: 'text-muted-foreground' };
  }
</script>

<div class="space-y-6 p-6">
  {#if error}
    <div class="rounded-md bg-destructive/10 p-3 text-sm text-destructive">{error}</div>
  {/if}

  {#if revealedSecret}
    <div class="space-y-3 rounded-md border p-4" data-testid="webhook-secret-panel">
      <p class="text-sm font-medium">New signing secret</p>
      <p class="text-sm text-muted-foreground">Copy the secret now — it will not be shown again. The previous secret no longer verifies.</p>
      <div class="flex gap-2">
        <Input readonly value={revealedSecret} class="font-mono text-xs" data-testid="webhook-secret-value" />
        <Button variant="outline" onclick={copySecret} data-testid="webhook-secret-copy">{copied ? 'Copied' : 'Copy'}</Button>
        <Button variant="ghost" onclick={() => (revealedSecret = null)} data-testid="webhook-secret-dismiss">Done</Button>
      </div>
    </div>
  {/if}

  {#if loading}
    <p class="text-muted-foreground py-8 text-center">Loading...</p>
  {:else if endpoint}
    <div class="flex items-center justify-between">
      <div>
        <div class="flex items-center gap-2">
          <h2 class="text-2xl font-bold tracking-tight font-mono text-sm">{endpoint.url}</h2>
          {#if endpoint.is_active}
            <Badge variant="default" class="bg-green-100 text-green-800">Active</Badge>
          {:else}
            <Badge variant="outline" class="text-muted-foreground">Disabled</Badge>
          {/if}
        </div>
        {#if endpoint.description}
          <p class="text-muted-foreground">{endpoint.description}</p>
        {/if}
      </div>
      <div class="flex gap-2">
        <Button variant="outline" onclick={toggleActive}>
          {endpoint.is_active ? 'Disable' : 'Enable'}
        </Button>
        <Button variant="outline" href="/settings/webhooks/{endpointId}/edit">Edit</Button>
        <Button variant="outline" onclick={rotateSecret}>Rotate Secret</Button>
      </div>
    </div>

    <!-- Subscriptions -->
    <Card.Root>
      <Card.Header>
        <Card.Title>Event Subscriptions</Card.Title>
        <Card.Description>Subscribe this endpoint to domain events.</Card.Description>
      </Card.Header>
      <Card.Content>
        {#if subscriptions.length === 0}
          <p class="text-sm text-muted-foreground py-4 text-center">No subscriptions configured.</p>
        {:else}
          <div class="space-y-2">
            {#each subscriptions as sub}
              <div class="flex items-center justify-between rounded-md border p-3">
                <div>
                  <span class="font-mono text-sm">{sub.event_domain}.{sub.event_entity ?? '*'}.{sub.event_type ?? '*'}</span>
                </div>
                <Button variant="ghost" size="sm" onclick={() => deleteSubscription(sub.id)}>Remove</Button>
              </div>
            {/each}
          </div>
        {/if}
        <form class="mt-4 grid gap-2 sm:grid-cols-4" data-testid="webhook-subscription-form" onsubmit={handleSubscribe}>
          <Input bind:value={subDomain} placeholder="domain" aria-label="Event domain" required data-testid="webhook-subscription-domain" />
          <Input bind:value={subEntity} placeholder="entity (blank = any)" aria-label="Event entity" data-testid="webhook-subscription-entity" />
          <Input bind:value={subEventType} placeholder="event type (blank = any)" aria-label="Event type" data-testid="webhook-subscription-event-type" />
          <Button type="submit" disabled={!subDomain || subscribing} data-testid="webhook-subscription-submit">{subscribing ? 'Subscribing...' : 'Subscribe'}</Button>
        </form>
      </Card.Content>
    </Card.Root>

    <!-- Delivery Log -->
    <Card.Root>
      <Card.Header>
        <Card.Title>Delivery Log</Card.Title>
        <Card.Description>Recent webhook delivery attempts.</Card.Description>
      </Card.Header>
      <Card.Content>
        {#if deliveries.length === 0}
          <p class="text-sm text-muted-foreground py-4 text-center">No deliveries yet.</p>
        {:else}
          <div class="space-y-2">
            {#each deliveries as delivery}
              <div class="flex items-center justify-between rounded-md border p-3 text-sm">
                <div class="flex items-center gap-3">
                  <Badge variant="default" class={statusBadge(delivery).class}>
                    {statusBadge(delivery).label}
                  </Badge>
                  <span class="text-muted-foreground">Attempt {delivery.attempt}</span>
                  <span class="text-muted-foreground">{new Date(delivery.created_at).toLocaleString()}</span>
                </div>
                {#if isFailed(delivery)}
                  <Button variant="outline" size="sm" onclick={() => handleRetry(delivery.id)} data-testid="webhook-delivery-retry">Retry</Button>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </Card.Content>
    </Card.Root>
  {/if}
</div>

