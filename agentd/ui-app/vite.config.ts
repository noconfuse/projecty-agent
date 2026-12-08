import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [sveltekit()],
  server: {
    // 5173 常被别的项目占用,固定 5174 不自动+1(strictPort),避开撞车
    port: 5174,
    strictPort: true,
    // lib/styles/{tokens,globals,components}.css 是指向网页端 frontend/ 的软链接，
    // dev server 默认只放行项目根，不放行的话解析到真实路径会被拒（构建期不受影响）。
    fs: { allow: ['../..'] },
    // agentd UI 默认绑 127.0.0.1:7861(main.rs::ui_port,AGENTD_UI_PORT 可改)
    proxy: {
      '/api': { target: 'http://127.0.0.1:7861', ws: true }
    }
  }
});
