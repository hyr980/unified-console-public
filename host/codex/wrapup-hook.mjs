// 旧 hooks.json 的兼容入口；无需重写用户配置便可安全升级。
// 不再处理任何自动催记、轮次门控或旧 wrapup.db。新安装使用 handover-hook.mjs。
import { runHandoverHook } from './handover-hook.mjs'
runHandoverHook()
