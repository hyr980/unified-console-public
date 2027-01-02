// Remote memory catalog is an ordinary-only discovery boundary. A tool advertised
// here must have a real R2 host route, and the backend's fixed principal remains
// authoritative for workspace and write permissions.
fn remote_memory_direct_tool(name:&str)->bool{
    matches!(name,"memory_search"|"memory_get"|"memory_list"|"memory_write"|"memory_edit"|"pool_search"|"pool_write"|"memory_call"|"transcript_search"|"episodic_draft")
}
fn remote_memory_denied(req_id:&Value,name:&str)->Value{
    json!({"jsonrpc":"2.0","id":req_id,"error":{"code":-32602,"message":format!("No authorized native ordinary memory route: {name}")}})
}
impl RemoteGatewayState{
    fn remote_memory_allowed_subtools(&self,modules:&HubModulesConfig)->Vec<&'static str>{
        let mut names=REMOTE_MEMORY_CALL_SUBTOOLS.to_vec();
        // The Web Gemini private MCP was explicitly authorized these ordinary
        // features. Other gateway members retain their previous umbrella, unless
        // the operator has already enabled the corresponding direct tool.
        for &name in REMOTE_NATIVE_MEMORY_SUBTOOLS{
            if self.standard_agent_id()=="gemini" || modules.is_builtin_tool_enabled(MOD_MEMORY,name){names.push(name);}
        }
        names
    }
    fn remote_memory_leaf_def(&self,name:&str,modules:&HubModulesConfig)->Option<Value>{
        if !self.remote_memory_allowed_subtools(modules).contains(&name){return None;}
        let garden=crate::garden::scan_cached();
        let shortcut=crate::tools::memory_shortcut_schema(&garden,name);
        let mut d=if let Some(def)=shortcut{def}else{
            resolve_builtin_tool_def(&self.standard_server.agent_id,&self.standard_server.layout.data_root,name,&garden)?
        };
        d=self.remote_memory_direct_def(name,d,modules);
        if matches!(name,"resume"|"recall"|"remember"){
            d["description"]=json!(match name{
                "resume"=>"Read the authorized native workspace handover only; no session wake or rebinding.",
                "recall"=>"Native scoped text recall, including formal scenarios; query required; fixed authenticated member/workspace.",
                _=>"Write an ST memory through the authorized fixed workspace; legacy kind preserved only as version note.",
            });
            if let Some(p)=d["inputSchema"]["properties"].as_object_mut(){if p.contains_key("workspace"){p["workspace"]["description"]=json!("Optional selector must match the principal's already authorized fixed workspace. No workspace grant is created.");}}
        }
        if name=="schema"{
            d["description"]=json!("Discover only the authorized native ordinary remote memory subtools; specify name for exact schema.");
            d["inputSchema"]["properties"]["name"]["description"]=json!("Optional authorized ordinary subtool name; omitted lists only this gateway's subtools.");
        }
        Some(d)
    }
    fn remote_memory_direct_def(&self,name:&str,mut d:Value,modules:&HubModulesConfig)->Value{
        match name{
            "memory_call"=>{
                d["description"]=json!("Native R2 ordinary memory shortcuts: read/search, scoped original text, formal scenario lists, private episodic draft. No maintenance authority; fixed authenticated member and workspace. Use schema for exact allowed subtools.");
                d["inputSchema"]["properties"]["tool"]["enum"]=json!(self.remote_memory_allowed_subtools(modules));
                d["inputSchema"]["properties"]["tool"]["description"]=json!("Only authorized native ordinary subtools; use schema for exact argument signatures.");
                d["inputSchema"]["properties"]["args"]["description"]=json!("Arguments for selected tool. Workspace is the authorized fixed selector; cannot change member or grant permissions.");
                d["inputSchema"]["properties"]["name"]=json!({"type":"string","description":"Optional compatibility alias for schema lookup; use args.name instead."});
                d["inputSchema"]["additionalProperties"]=json!(false);
            }
            "pool_search"=>{
                if let Some(p)=d["inputSchema"]["properties"].as_object_mut(){p.remove("kind");}
                d["description"]=json!("Native R2 ST textual search in authorized scope. Legacy category filtering is not supported.");
                d["inputSchema"]["additionalProperties"]=json!(false);
            }
            "pool_write"=>{d["description"]=json!("Write native ST in authorized scope; legacy kind stored only as version note, not a taxonomy/category assignment.");
                d["inputSchema"]["additionalProperties"]=json!(false);}
            "memory_list"=>{d["description"]=json!("List native memories in authorized fixed scope; use layer=episodic for formal personal scenario search, query for text. No legacy category/domain filters.");}
            "transcript_search"=>{d["description"]=json!("Native exact scoped raw transcript search; requires the authenticated member's existing workspace access. Returns real backend permission errors.");}
            "episodic_draft"=>{d["description"]=json!("Enqueue private episodic draft in an existing authorized fixed workspace/session. Not a maintenance grant and not automatically recalled.");}
            _=>{}
        }
        d
    }
    fn remote_memory_schema_reply(&self,req_id:&Value,arguments:&Value,modules:&HubModulesConfig)->Value{
        let nested=arguments.get("args").and_then(|a|a.get("name")).and_then(Value::as_str).map(str::trim);
        let top=arguments.get("name").and_then(Value::as_str).map(str::trim);
        if nested.zip(top).is_some_and(|(a,b)|a!=b){return remote_memory_denied(req_id,"conflicting schema names");}
        let sub=nested.or(top).unwrap_or("");
        let payload=if sub.is_empty(){
            let mut shortcuts=Vec::new();let mut extended=Vec::new();
            for n in self.remote_memory_allowed_subtools(modules){
                if let Some(d)=self.remote_memory_leaf_def(n,modules){
                    let entry=json!({"name":n,"layer":if matches!(n,"schema"|"resume"|"recall"|"remember"){"mcp-shortcut"}else{"extended"},"what":d["description"]});
                    if matches!(n,"schema"|"resume"|"recall"|"remember"){shortcuts.push(entry);}else{extended.push(entry);}
                }
            }
            json!({"ok":true,"shortcuts":shortcuts,"extendedTools":extended,"hint":"memory_call({tool:'schema',args:{name:'<authorized subtool>'}}) for actual native schema; no maintenance tools."})
        }else{
            let Some(d)=self.remote_memory_leaf_def(sub,modules) else{return remote_memory_denied(req_id,sub);};
            json!({"ok":true,"name":sub,"layer":if matches!(sub,"schema"|"resume"|"recall"|"remember"){"mcp-shortcut"}else{"extended"},"tool":d})
        };
        json!({"jsonrpc":"2.0","id":req_id,"result":{"content":[{"type":"text","text":serde_json::to_string_pretty(&payload).unwrap_or_default()}]}})
    }
}

// An empty response is not evidence that an actual workspace was granted.
fn annotate_remote_memory_read(name:&str,args:&Value,mut response:Value)->Value{
    let sub=if name=="memory_call"{args.get("tool").and_then(Value::as_str).unwrap_or("")}else{name};
    if !matches!(sub,"resume"|"recall"|"memory_search"|"memory_get"|"memory_list"|"pool_search"|"transcript_search"){return response;}
    if let Some(content)=response.get_mut("result").and_then(|v|v.get_mut("content")).and_then(Value::as_array_mut){
        if let Some(block)=content.first_mut(){
            if let Some(mut data)=block.get("text").and_then(Value::as_str).and_then(|s|serde_json::from_str::<Value>(s).ok()){
                if let Some(obj)=data.as_object_mut(){
                    obj.entry("gatewayScopePolicy").or_insert(json!({
                        "workspaceGrant":"not_established_by_query_result",
                        "unregisteredScope":"global_only_readonly",
                        "workspaceAccessRequiresGrant":true,
                        "notice":"An empty result does not establish workspace authorization. Unregistered scope permits global read-only access only; scoped data and writes require the backend's actual workspace grant. Native statuses are unchanged."
                    }));
                    if let Ok(encoded)=serde_json::to_string_pretty(&data){block["text"]=json!(encoded);}
                }
            }
        }
    }
    response
}
