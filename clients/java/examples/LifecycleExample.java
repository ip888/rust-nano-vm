import app.nanovm.sdk.CreateVmRequest;
import app.nanovm.sdk.ExecRequest;
import app.nanovm.sdk.ForkResult;
import app.nanovm.sdk.NanoVmClient;
import app.nanovm.sdk.NetBackend;
import app.nanovm.sdk.PortForward;
import app.nanovm.sdk.SnapshotResource;
import app.nanovm.sdk.VmResource;
import java.net.URI;
import java.util.List;

public final class LifecycleExample {
    public static void main(String[] args) {
        try (NanoVmClient client = NanoVmClient.builder(URI.create("http://127.0.0.1:8080"))
                .apiTokenFromEnvironment()
                .build();
                VmResource vm = client.vm(client.createVm(CreateVmRequest.builder()
                        .vcpus(2)
                        .memoryMib(2048)
                        .netBackend(NetBackend.SMOLTCP)
                        .portForwards(List.of(PortForward.loopback(8080, 0)))
                        .build()))) {
            vm.start();
            System.out.println(vm.exec(ExecRequest.of("/bin/hostname")).stdout());

            try (SnapshotResource snapshot = client.snapshot(vm.snapshot().id())) {
                ForkResult fork = snapshot.fork();
                try (VmResource forked = client.vm(fork.vm())) {
                    System.out.printf("forked VM %d in %d ms%n", forked.id(), fork.forkMs());
                }
            }
        }
    }
}
