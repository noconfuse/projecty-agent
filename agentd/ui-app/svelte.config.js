import adapter from '@sveltejs/adapter-static';

const config = {
  kit: {
    // 纯 SPA:静态产物由 agentd 后端 axum 托管(ServeDir + index.html 兜底),
    // 无 node 服务端。dev 期走 vite proxy 到 agentd。
    adapter: adapter({ fallback: 'index.html' })
  }
};

export default config;
