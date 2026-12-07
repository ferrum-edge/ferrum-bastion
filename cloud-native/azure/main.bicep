// Ferrum Edge on a single Azure VM (experimental; Bicep NOT validated - no Bicep compiler was
// available when this was written, see README.md).
//
// Creates: a user-assigned managed identity, "Key Vault Secrets User" on exactly the listed
// secrets, an NSG (proxy ports only; admin ports and SSH explicitly denied), a NIC without a
// public IP unless createPublicIp, and an Ubuntu 24.04 Trusted Launch VM whose custom data is
// rendered by render.sh from terraform/modules/common/edge-cloud-init (the same install document
// the Terraform fleets use). Brownfield: the VNet/subnet and the Key Vault must already exist.

targetScope = 'resourceGroup'

@description('Azure location (defaults to the resource group location).')
param location string = resourceGroup().location

@description('Name prefix for every resource (letters, digits, hyphens).')
@minLength(1)
@maxLength(40)
param namePrefix string

@description('Bastion stack and environment names, recorded as ownership tags.')
param stackName string
param environmentName string

@description('Extra tags. managed-by, bastion-stack and bastion-environment are always set.')
param tags object = {}

@description('Existing subnet resource ID for the VM. It needs outbound HTTPS (release download, Key Vault).')
param subnetId string

@description('Client CIDRs allowed to the proxy ports. Required; use ["0.0.0.0/0"] deliberately for a public gateway.')
@minLength(1)
param proxyIngressCidrs array

@description('Open UDP 443 for HTTP/3 (the custom data must also enable it: render.sh enable_http3 = true).')
param enableHttp3 bool = false

@description('Attach a Standard static public IP to the NIC. Default false: reach the VM privately or put a load balancer in front.')
param createPublicIp bool = false

@description('VM size.')
param vmSize string = 'Standard_D2s_v5'

@description('Availability zone ("" for none).')
param zone string = ''

@description('Encryption at host (temp disk and caches). Needs the Microsoft.Compute/EncryptionAtHost feature registered on the subscription.')
param encryptionAtHost bool = false

@description('Local admin user (SSH key only; port 22 is denied by the NSG).')
param adminUsername string = 'ferrumadmin'

@description('OpenSSH public key for the admin user.')
param sshPublicKey string

@description('Name of an existing Key Vault (RBAC model) in this resource group holding the Edge secrets ("" for none).')
param keyVaultName string = ''

@description('Key Vault secret names the VM may read (the values of edge_secrets in render.sh inputs).')
param secretNames array = []

@description('Base64 cloud-init produced by render.sh (customdata.parameters.json). Holds setting names and secret names only.')
@maxLength(87380)
param customData string

var allTags = union(tags, {
  'managed-by': 'ferrum-bastion'
  'bastion-stack': stackName
  'bastion-environment': environmentName
})

// Built-in role "Key Vault Secrets User".
var keyVaultSecretsUserRoleId = '4633458b-17de-408a-b874-0445c86b69e6' // gitleaks:allow (public built-in role definition ID)

var proxyRules = [
  {
    name: 'allow-edge-proxy-tcp'
    properties: {
      priority: 200
      direction: 'Inbound'
      access: 'Allow'
      protocol: 'Tcp'
      sourceAddressPrefixes: proxyIngressCidrs
      sourcePortRange: '*'
      destinationAddressPrefix: '*'
      destinationPortRanges: ['80', '443']
    }
  }
]

var http3Rule = {
  name: 'allow-edge-proxy-udp'
  properties: {
    priority: 210
    direction: 'Inbound'
    access: 'Allow'
    protocol: 'Udp'
    sourceAddressPrefixes: proxyIngressCidrs
    sourcePortRange: '*'
    destinationAddressPrefix: '*'
    destinationPortRange: '443'
  }
}

var http3Rules = enableHttp3 ? [http3Rule] : []

// Explicit denies beat Azure's default AllowVnetInBound (65000).
var denyRules = [
  {
    name: 'deny-edge-admin'
    properties: {
      priority: 1000
      direction: 'Inbound'
      access: 'Deny'
      protocol: '*'
      sourceAddressPrefix: '*'
      sourcePortRange: '*'
      destinationAddressPrefix: '*'
      destinationPortRanges: ['9000', '9443']
    }
  }
  {
    name: 'deny-ssh'
    properties: {
      priority: 1010
      direction: 'Inbound'
      access: 'Deny'
      protocol: 'Tcp'
      sourceAddressPrefix: '*'
      sourcePortRange: '*'
      destinationAddressPrefix: '*'
      destinationPortRange: '22'
    }
  }
]

resource identity 'Microsoft.ManagedIdentity/userAssignedIdentities@2023-01-31' = {
  name: '${namePrefix}-edge'
  location: location
  tags: allTags
}

resource vault 'Microsoft.KeyVault/vaults@2023-07-01' existing = if (!empty(keyVaultName)) {
  name: keyVaultName
}

resource secrets 'Microsoft.KeyVault/vaults/secrets@2023-07-01' existing = [
  for name in secretNames: {
    parent: vault
    name: name
  }
]

// One role assignment per declared secret, never vault-wide.
resource secretAccess 'Microsoft.Authorization/roleAssignments@2022-04-01' = [
  for (name, i) in secretNames: {
    name: guid(secrets[i].id, identity.id, keyVaultSecretsUserRoleId)
    scope: secrets[i]
    properties: {
      roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', keyVaultSecretsUserRoleId)
      principalId: identity.properties.principalId
      principalType: 'ServicePrincipal'
    }
  }
]

resource nsg 'Microsoft.Network/networkSecurityGroups@2023-11-01' = {
  name: '${namePrefix}-edge'
  location: location
  tags: allTags
  properties: {
    securityRules: concat(proxyRules, http3Rules, denyRules)
  }
}

resource publicIp 'Microsoft.Network/publicIPAddresses@2023-11-01' = if (createPublicIp) {
  name: '${namePrefix}-edge'
  location: location
  tags: allTags
  sku: {
    name: 'Standard'
  }
  zones: empty(zone) ? [] : [zone]
  properties: {
    publicIPAllocationMethod: 'Static'
  }
}

resource nic 'Microsoft.Network/networkInterfaces@2023-11-01' = {
  name: '${namePrefix}-edge'
  location: location
  tags: allTags
  properties: {
    networkSecurityGroup: {
      id: nsg.id
    }
    ipConfigurations: [
      {
        name: 'ipconfig1'
        properties: {
          subnet: {
            id: subnetId
          }
          privateIPAllocationMethod: 'Dynamic'
          publicIPAddress: createPublicIp ? { id: publicIp.id } : null
        }
      }
    ]
  }
}

// Encryption at host (checkov CKV_AZURE_97 / CKV_AZURE_151) is opt-in through encryptionAtHost: it
// needs a per-subscription feature registration. Managed disks are always encrypted at rest, and
// Edge secrets live only on tmpfs (/run/ferrum-secrets), never on the temp disk or cache.
resource vm 'Microsoft.Compute/virtualMachines@2024-03-01' = {
  name: '${namePrefix}-edge'
  location: location
  tags: allTags
  zones: empty(zone) ? [] : [zone]
  identity: {
    type: 'UserAssigned'
    userAssignedIdentities: {
      '${identity.id}': {}
    }
  }
  properties: {
    hardwareProfile: {
      vmSize: vmSize
    }
    securityProfile: {
      encryptionAtHost: encryptionAtHost
      securityType: 'TrustedLaunch'
      uefiSettings: {
        secureBootEnabled: true
        vTpmEnabled: true
      }
    }
    storageProfile: {
      imageReference: {
        publisher: 'Canonical'
        offer: 'ubuntu-24_04-lts'
        sku: 'server'
        version: 'latest'
      }
      osDisk: {
        createOption: 'FromImage'
        deleteOption: 'Delete'
        managedDisk: {
          storageAccountType: 'Premium_LRS'
        }
      }
    }
    osProfile: {
      computerName: take('${namePrefix}-edge', 64)
      adminUsername: adminUsername
      customData: customData
      // No VM extensions (Azure Monitor agent, Run Command): nothing here needs one. Edit to true if
      // you add monitoring extensions.
      allowExtensionOperations: false
      linuxConfiguration: {
        disablePasswordAuthentication: true
        provisionVMAgent: true
        ssh: {
          publicKeys: [
            {
              path: '/home/${adminUsername}/.ssh/authorized_keys'
              keyData: sshPublicKey
            }
          ]
        }
      }
    }
    networkProfile: {
      networkInterfaces: [
        {
          id: nic.id
          properties: {
            deleteOption: 'Delete'
          }
        }
      ]
    }
    diagnosticsProfile: {
      bootDiagnostics: {
        enabled: true
      }
    }
  }
  // The boot-time secret helper retries for up to 10 minutes, but granting first avoids the wait.
  dependsOn: [
    secretAccess
  ]
}

output privateIpAddress string = nic.properties.ipConfigurations[0].properties.privateIPAddress
output publicIpAddress string = createPublicIp ? publicIp.properties.ipAddress : ''
output identityPrincipalId string = identity.properties.principalId
output vmName string = vm.name
