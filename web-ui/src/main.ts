import './assets/main.css'
import { createApp } from 'vue'
import App from './App.vue'
import { startTheme } from './lib/theme'

startTheme()
createApp(App).mount('#app')
