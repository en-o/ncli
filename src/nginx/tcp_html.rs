use std::sync::Arc;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::{Error, response::{IntoResponse}, Router};
use axum::body::{Body, BodyDataStream, Bytes, to_bytes};
use axum::response::{Response};
use axum::routing::any;
use reqwest::{Client};
use reqwest::Method as ReqwestMethod;
use tokio::net::TcpListener;
use tower_http::services::{ServeDir};

use axum::http::Method as AxumMethod;
use futures::stream::Next;
use futures::StreamExt;
use hyper::{Request};


struct RedirectParams {
    third_party_api: String,
    client: Client,
    proxy_prefix: String
}

/// 静态文件服务器[代理html]
/// # 参数
/// - path : html根目录路径
/// - port : 访问端口
/// - prefix : 访问前缀
/// - proxy : 代理接口 - 可选 [为空不处理，e.g 192.168.1.1:8200]
/// - proxy_prefix : 代理前缀 - 可选 [127.0.0.1:port/proxyPrefix -> proxyApi]
#[tokio::main]
pub(crate) async fn dispose_html<'a>(path: &Option<String>
                                     , port: &u16
                                     , prefix: &Option<String>
                                     , proxy:  &Option<String>
                                     , proxy_prefix: &Option<String>) {

    // 处理html根目录路径
    let root_dir = "./".to_string();
    let path_str =  path.as_ref().unwrap_or(&root_dir);
    // 构建资源目录
    let serve_dir
        = ServeDir::new(path_str);
    // 构建前缀
    let def_prefix = "/".to_string();
    let  prefix_str = prefix.as_ref().unwrap_or(&def_prefix);
    println!("browse: http://127.0.0.1:{}{}", port, prefix_str);

    // 创建 tcp 连接
    let addr = format!("0.0.0.0:{}",port);
    let listener =  TcpListener::bind(addr).await.unwrap();

    let mut app =  Router::new();

    match proxy{
        Some(third_party_api) => {
            match proxy_prefix {
                Some(pp) => {
                    let client = Client::new();
                    let params = Arc::new(RedirectParams {
                        third_party_api:third_party_api.to_string()
                        , client
                        , proxy_prefix:pp.to_string()
                    });
                    let proxy_prefix_all = format!("/{}/*path", pp);
                    app = app
                        .route(
                            &*proxy_prefix_all,
                            any(|req: Request<Body>| forward_api(req, params))
                        )
                        .nest_service(prefix_str, serve_dir.clone())
                        .fallback(handler_404);
                }
                None => {
                    // 接口 [  将  `prefix_str`  URL 映射到  serve_dir 目录下的哪些文件]
                    app = Router::new()
                        .nest_service(prefix_str.as_str(), serve_dir.clone())
                        // 访问不存在的接口 统一返回404
                        .fallback(handler_404);
                }
            }
        }
        None => {
            // 接口 [  将  `prefix_str`  URL 映射到  serve_dir 目录下的哪些文件]
            app = Router::new()
                .nest_service(prefix_str.as_str(), serve_dir.clone())
                // 访问不存在的接口 统一返回404
                .fallback(handler_404);
        }
    }

    // 启动服务
    axum::serve(listener, app).await.unwrap();

}

/// 转发请求
/// # 参数
/// - uri : Uri
/// - third_party_api : 192.168.0.15:8200
async fn forward_api<'a>(req: Request<Body>, state: Arc<RedirectParams>) -> Response  {
    let proxy_prefix_all = format!("http://{}/",state.third_party_api);

    // 删除前端定义的前缀
    let remove = format!("/{}/",state.proxy_prefix);
    let url_path =  &req.uri().path().replace(remove.as_str(), "");
    println!("url str :  {}, url_path: {}", req.uri(), url_path);

    // 构造新的 URI
    let new_uri = proxy_prefix_all.to_owned() + url_path;
    println!("forward_api: {}", new_uri);
    // https://www.cnblogs.com/RioTian/p/18067531
    let mut request_builder =  state.client.request(convert_method(req.method()), new_uri);
    // 遍历axum请求的头部并将它们添加到reqwest请求中
    // todo host无法被转发[转发会导致接口访问失败]，不清楚为什么，这里打个标记
    for (name, value) in req.headers().iter() {
        if !name.eq("host")
            // name.eq("user-agent")
            // || name.eq("content-type")
            // || name.eq("accept")
            // || name.eq("token")
            // || name.eq("accept-language")
            // || name.eq("accept-encoding")
            // || name.eq("host")
            // || name.eq("user-agent")
            // || name.eq("origin")
        {
            // println!("req.headers() name: {:?}",name.as_str());
            // println!("req.headers() value: {:?}",value.to_str().unwrap());
            request_builder = request_builder.header(name.as_str(), value.to_str().unwrap());
        }
        // println!("req.headers() name: {:?} , value: {:?} ",name.as_str(),value.to_str().unwrap());
        // request_builder = request_builder.header(name.as_str(), value.to_str().unwrap());
        // request_builder = request_builder.header(reqwest::header::CONTENT_TYPE, "application/json");
    }

    // 请求数据
    // println!("body {:?}", req.into_body().into_data_stream().next().await.unwrap());
    if let Some(Ok(bytes)) = req.into_body().into_data_stream().next().await {
        // println!("body: {:?}", body);
        request_builder = request_builder.body(bytes);
    }

    let reqwest_response = match request_builder
        .send().await {
            Ok(res) => res,
            Err(err) => {
                tracing::error!(%err, "request failed");
                return (StatusCode::BAD_REQUEST, Body::empty()).into_response();
            }
    };
    let response_builder = Response::builder().status(reqwest_response.status().as_u16());

    // Here the mapping of headers is required due to reqwest and axum differ on the http crate versions
    let mut headers = HeaderMap::with_capacity(reqwest_response.headers().len());
    headers.extend(reqwest_response.headers().into_iter().map(|(name, value)| {
        let name = HeaderName::from_bytes(name.as_ref()).unwrap();
        let value = HeaderValue::from_bytes(value.as_ref()).unwrap();
        (name, value)
    }));
    response_builder
        .body(Body::from_stream(reqwest_response.bytes_stream()))
        // This unwrap is fine because the body is empty here
        .unwrap()
}


/// 全局404页面
async fn handler_404() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "接口不存在")
}


/// axum -> reqwest
fn convert_method(axum_method: &AxumMethod) -> ReqwestMethod {
    match axum_method {
        &AxumMethod::GET => ReqwestMethod::GET,
        &AxumMethod::POST => ReqwestMethod::POST,
        &AxumMethod::PUT => ReqwestMethod::PUT,
        &AxumMethod::DELETE => ReqwestMethod::DELETE,
        &AxumMethod::HEAD => ReqwestMethod::HEAD,
        &AxumMethod::OPTIONS => ReqwestMethod::OPTIONS,
        &AxumMethod::CONNECT => ReqwestMethod::CONNECT,
        &AxumMethod::TRACE => ReqwestMethod::TRACE,
        &AxumMethod::PATCH => ReqwestMethod::PATCH,
        _ => ReqwestMethod::GET, // 默认使用 GET 方法
    }
}