package web.routes

import tsproto.Json
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.Application
import io.ktor.server.application.ApplicationCall
import io.ktor.server.response.header
import io.ktor.server.response.respond
import io.ktor.server.response.respondText
import io.ktor.server.routing.get
import io.ktor.server.routing.Route
import web.*
import web.security.*
import web.routes.*

internal fun Route.authRoutes(access: Access) {
    /** What a front end needs to know before it asks for a token: whether one is needed at all. */
    get("/auth") {
        call.respondText(
            Json.write(mapOf("required" to (access.token != null))),
            io.ktor.http.ContentType.Application.Json,
        )
    }
}

internal data class GitHubCallbackResult(val result: String, val account: RememberedAccount? = null)
/** 302 跳转：Location 由调用方按固定来源拼装，不接受用户可控地址。 */
internal suspend fun ApplicationCall.redirectTo(url: String) {
    response.header(HttpHeaders.Location, url)
    respond(HttpStatusCode.Found)
}
