import Root from './Root.svelte';
import { mount } from 'svelte';

const app = mount(Root, {
  target: document.getElementById('root')!,
});

export default app;
