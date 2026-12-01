import { defineConfig, loadEnv } from 'vite'
import vue from '@vitejs/plugin-vue'
import { fileURLToPath } from 'node:url'

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), '')
  const proxyTarget = env.VITE_API_PROXY
  return {
    plugins: [vue()],
    // 工作区 SDK 按源码路径解析，避免 node_modules 软链指向其他检出时打包到别的副本。
    resolve: { alias: { '@sevenboard/api': fileURLToPath(new URL('../packages/api/src/index.ts', import.meta.url)) } },
    server: proxyTarget
      ? {
          proxy: {
            '/api': { target: proxyTarget, changeOrigin: true },
          },
        }
      : undefined,
  }
})
