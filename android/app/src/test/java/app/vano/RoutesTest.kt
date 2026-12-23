package app.vano

import android.net.*
import java.net.InetAddress
import org.junit.Assert.*
import org.junit.Test
import org.mockito.Mockito.*

class RoutesTest {
    private val publicIp = InetAddress.getByName("94.26.61.21")
    private val lan = InetAddress.getByName("192.168.4.27")
    private val mesh = InetAddress.getByName("100.100.1.1")
    private val cm = mock(ConnectivityManager::class.java)
    private val physical = mock(Network::class.java)
    private val props = mock(LinkProperties::class.java)
    private val routes = Routes(cm)

    init {
        val caps = mock(NetworkCapabilities::class.java)
        `when`(caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)).thenReturn(true)
        `when`(cm.activeNetwork).thenReturn(physical)
        `when`(cm.getNetworkCapabilities(physical)).thenReturn(caps)
        `when`(cm.getLinkProperties(physical)).thenReturn(props)
        `when`(physical.networkHandle).thenReturn(1L)
    }

    private fun path(ip: InetAddress?, prefix: Int, gateway: Boolean = false): RouteInfo {
        val dest = mock(IpPrefix::class.java)
        `when`(dest.prefixLength).thenReturn(prefix)
        val route = mock(RouteInfo::class.java)
        `when`(route.destination).thenReturn(dest)
        `when`(route.isDefaultRoute).thenReturn(prefix == 0)
        `when`(route.hasGateway()).thenReturn(gateway)
        `when`(route.type).thenReturn(RouteInfo.RTN_UNICAST)
        for (addr in listOf(lan, publicIp, mesh)) {
            `when`(route.matches(addr)).thenReturn(ip != null && (prefix == 0 || ip == addr))
        }
        return route
    }

    @Test fun mobile464xlat() {
        // rmnet solo expone ::/0. v4-rmnet añade 0.0.0.0/0 sin pasarela.
        val v6 = path(null, 0, true)
        val clat = path(publicIp, 0)
        for (visible in listOf(listOf(v6), listOf(v6, clat), listOf(clat))) {
            `when`(props.routes).thenReturn(visible)
            assertEquals(1L, routes.network(publicIp, 1))
            assertFalse(routes.changed(physical, props))
            assertEquals(0L, routes.network(lan, 0))
        }
        `when`(props.routes).thenReturn(emptyList())
        assertTrue(routes.changed(physical, props))
        assertEquals(0L, routes.network(publicIp, 1))
    }

    @Test fun addressRefresh() {
        val local = path(lan, 22)
        val v4 = mock(LinkAddress::class.java)
        val v6 = mock(LinkAddress::class.java)
        `when`(props.routes).thenReturn(listOf(local))
        `when`(v4.address).thenReturn(InetAddress.getByName("192.168.5.40"))
        `when`(v4.prefixLength).thenReturn(22)
        `when`(v6.address).thenReturn(InetAddress.getByName("2001:db8::1"))
        `when`(props.linkAddresses).thenReturn(listOf(v4))
        assertEquals(1L, routes.network(lan, 0))
        `when`(props.linkAddresses).thenReturn(listOf(v6, v4))
        assertFalse(routes.changed(physical, props))
        `when`(v4.prefixLength).thenReturn(24)
        assertTrue(routes.changed(physical, props))
    }

    @Test fun splitVpnAndExitNode() {
        val vpn = mock(Network::class.java)
        val caps = mock(NetworkCapabilities::class.java)
        val split = mock(LinkProperties::class.java)
        val client = mock(LinkAddress::class.java)
        `when`(vpn.networkHandle).thenReturn(2L)
        `when`(cm.activeNetwork).thenReturn(vpn)
        `when`(cm.getNetworkCapabilities(vpn)).thenReturn(caps)
        `when`(cm.getLinkProperties(vpn)).thenReturn(split)
        val local = path(lan, 22)
        val outside = path(publicIp, 0, true)
        val overlay = path(mesh, 32)
        `when`(props.routes).thenReturn(listOf(local, outside))
        `when`(split.routes).thenReturn(listOf(overlay))
        assertEquals(0L, routes.network(publicIp, 1))
        routes.physical = physical
        assertEquals(2L, routes.network(lan, 0))
        assertEquals(2L, routes.network(publicIp, 1))
        assertEquals(0L, routes.network(mesh, 2))
        `when`(client.address).thenReturn(InetAddress.getByName("100.100.1.2"))
        `when`(split.linkAddresses).thenReturn(listOf(client))
        assertEquals(2L, routes.network(mesh, 2))
        `when`(split.routes).thenReturn(listOf(outside))
        assertTrue(routes.changed(vpn, split))
        assertEquals(-1L, routes.network(publicIp, 1))
        assertEquals(-1L, routes.network(lan, 0))
        assertEquals(0L, routes.network(mesh, 2))
    }
}
