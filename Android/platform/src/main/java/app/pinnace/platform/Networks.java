package app.pinnace.platform;

import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;

import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Tells the physical networks the host may go out by beside the VPN, wired ones first. Whether that is Wi-Fi or cellular
 * is the system's choice: the cellular ones are told only while the system goes by cellular, and the others only while
 * it doesn't.
 */
final class Networks extends ConnectivityManager.NetworkCallback {
    private final Map<Network, NetworkCapabilities> capabilities = new LinkedHashMap<>();
    private final Map<Network, LinkProperties> links = new LinkedHashMap<>();
    /** Of the network the system goes by; a VPN has the transports of those below it too. Null while there is none. */
    private NetworkCapabilities system;
    private String told = "";

    Networks(ShellContext shell) {
        try {
            // A request leaves VPNs out unless it asks for them.
            NetworkRequest request = new NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build();
            ConnectivityManager connectivity = shell.getSystemService(ConnectivityManager.class);
            connectivity.registerDefaultNetworkCallback(new ConnectivityManager.NetworkCallback() {
                @Override
                public void onCapabilitiesChanged(Network network, NetworkCapabilities now) {
                    system = now;
                    tell();
                }

                @Override
                public void onLost(Network network) {
                    system = null;
                    tell();
                }
            });
            connectivity.registerNetworkCallback(request, this);
        } catch (RuntimeException error) {
            Platform.fail("networks", error);
        }
    }

    // Both come once for every network as it appears, the capabilities first, and all calls on one thread.

    @Override
    public void onCapabilitiesChanged(Network network, NetworkCapabilities now) {
        capabilities.put(network, now);
        tell();
    }

    @Override
    public void onLinkPropertiesChanged(Network network, LinkProperties now) {
        links.put(network, now);
        tell();
    }

    @Override
    public void onLost(Network network) {
        capabilities.remove(network);
        links.remove(network);
        tell();
    }

    private void tell() {
        boolean cellular = system != null ? isCellular(system) : capabilities.values().stream().allMatch(Networks::isCellular);
        StringBuilder list = new StringBuilder();
        for (boolean wired : new boolean[] {true, false}) {
            links.forEach((network, link) -> {
                NetworkCapabilities now = capabilities.get(network);
                if (now != null && link.getInterfaceName() != null && isCellular(now) == cellular
                        && now.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == wired) {
                    list.append(network.getNetworkHandle()).append(' ').append(link.getInterfaceName()).append('\n');
                }
            });
        }
        // The capabilities change with every change of the signal.
        if (!list.toString().equals(told)) {
            told = list.toString();
            Platform.networks(told);
        }
    }

    private static boolean isCellular(NetworkCapabilities network) {
        return network.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
                && !network.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                && !network.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET);
    }
}
